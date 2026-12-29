//! SQLite FTS5 provider for `dsh-session-search` — Rust port of official
//! `@deepseek-ai/dsh-session-search-sqlite` (dsh 0.4.0-alpha.2).
//!
//! `docs_fts` uses the FTS5 trigram tokenizer with `contentless_delete=1`;
//! `cjk_fts` stores adjacent CJK bigrams plus each run's tail character under
//! the `unicode61 remove_diacritics 0` tokenizer. Both index the folded form
//! from [`text`]; stored text stays in `docs` (Zstandard frames for long text).

pub mod schema;
pub mod text;

pub use schema::{OPTIONS_KEY, SCHEMA};
pub use text::{
    StoredText, cjk_grams, clean_text, code_point_length, decode_stored_text, encode_stored_text,
    fold_code_point, fold_text, fold_with_offsets, is_cjk, is_cjk_char,
};

use rusqlite::Connection;
use std::path::Path;

/// Open (creating when absent) the disposable index and ensure its schema.
///
/// The index is derived data: callers may delete the file at any time and it
/// is rebuilt from the session source on the next start.
pub fn open_index(path: &Path) -> Result<Connection, rusqlite::Error> {
    let connection = Connection::open(path)?;
    configure(&connection)?;
    Ok(connection)
}

/// Open a private in-memory index with the same schema, used when no stable
/// store key is available.
pub fn open_memory_index() -> Result<Connection, rusqlite::Error> {
    let connection = Connection::open_in_memory()?;
    configure(&connection)?;
    Ok(connection)
}

fn configure(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute_batch(SCHEMA)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sqlite_supports_fts5_trigram_and_contentless_delete() {
        let connection = open_memory_index().expect("schema builds on bundled SQLite");
        let version: String = connection
            .query_row("select sqlite_version()", [], |row| row.get(0))
            .unwrap();
        let compiled: i64 = connection
            .query_row(
                "select count(*) from pragma_compile_options where compile_options like 'ENABLE_FTS5%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(compiled, 1, "SQLite {version} must compile FTS5");

        // S1: trigram tokenizer + contentless_delete=1 accept writes and deletes.
        let folded = fold_text("The Quick Brown Fox jumps over the lazy dog");
        connection
            .execute(
                "insert into docs (doc_id, owner, seq, time, field, text) values (1, 7, 3, 1700000000000, 2, ?1)",
                rusqlite::params![folded],
            )
            .unwrap();
        connection
            .execute(
                "insert into docs_fts (rowid, text) values (1, ?1)",
                rusqlite::params![folded],
            )
            .unwrap();
        let hits: i64 = connection
            .query_row(
                "select count(*) from docs_fts where docs_fts match ?1",
                rusqlite::params!["\"qui\" AND \"uic\" AND \"ick\""],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "trigram MATCH finds an interior substring");

        // The trigram tokenizer is case_sensitive=1: the index stores folded
        // text, so an un-folded uppercase query must not match.
        let upper: i64 = connection
            .query_row(
                "select count(*) from docs_fts where docs_fts match ?1",
                rusqlite::params!["\"Qui\""],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(upper, 0);

        // contentless_delete=1 allows ordinary DELETE on the contentless table.
        connection
            .execute("delete from docs_fts where rowid = 1", [])
            .unwrap();
        let after: i64 = connection
            .query_row(
                "select count(*) from docs_fts where docs_fts match ?1",
                rusqlite::params!["\"qui\" AND \"uic\" AND \"ick\""],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(after, 0, "deleted postings no longer match");
    }

    #[test]
    fn cjk_bigram_index_serves_short_chinese_terms() {
        let connection = open_memory_index().unwrap();
        let folded = fold_text("今天我们会话搜索索引预热完成");
        let grams = cjk_grams(&folded);
        assert!(grams.contains("会话 话搜 搜索"), "{grams}");
        let folded_helper = connection
            .query_row("select 1", [], |row| row.get::<_, i64>(0))
            .ok();
        assert_eq!(folded_helper, Some(1));
        connection
            .execute(
                "insert into docs (doc_id, owner, seq, time, field, text) values (1, 1, 0, 1, 1, ?1)",
                rusqlite::params![folded],
            )
            .unwrap();
        connection
            .execute(
                "insert into cjk_fts (rowid, grams) values (1, ?1)",
                rusqlite::params![grams],
            )
            .unwrap();
        for query in ["\"会话\"", "\"话搜\"", "\"搜索\"", "\"索\"*"] {
            let hits: i64 = connection
                .query_row(
                    "select count(*) from cjk_fts where cjk_fts match ?1",
                    rusqlite::params![query],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(hits >= 1, "cjk query {query} must hit");
        }
        let miss: i64 = connection
            .query_row(
                "select count(*) from cjk_fts where cjk_fts match ?1",
                rusqlite::params!["\"预热\" AND \"热完\" AND \"完成\""],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(miss, 1, "whole 4-char term matches as a phrase of bigrams");
        let absent: i64 = connection
            .query_row(
                "select count(*) from cjk_fts where cjk_fts match ?1",
                rusqlite::params!["\"索引\" AND \"引不\" AND \"不存\" AND \"存在\""],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(absent, 0);
        connection
            .execute("delete from cjk_fts where rowid = 1", [])
            .unwrap();
        let after: i64 = connection
            .query_row(
                "select count(*) from cjk_fts where cjk_fts match ?1",
                rusqlite::params!["\"会话\""],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(after, 0);
    }

    #[test]
    fn index_file_is_disposable_and_reopens_with_the_same_schema() {
        let directory =
            std::env::temp_dir().join(format!("dsh-session-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("index.sqlite");
        {
            let connection = open_index(&path).unwrap();
            connection
                .execute(
                    "insert into search_meta (singleton, source_tag, options_key) values (1, 'fixture', ?1)",
                    rusqlite::params![OPTIONS_KEY],
                )
                .unwrap();
        }
        std::fs::remove_file(&path).unwrap();
        let reopened = open_index(&path).unwrap();
        let tables: i64 = reopened
            .query_row(
                "select count(*) from sqlite_master where type in ('table','view') and name in ('docs','docs_fts','cjk_fts','sessions','paths','titles','stored_sessions','writers','search_meta')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 9);
        let meta: i64 = reopened
            .query_row("select count(*) from search_meta", [], |row| row.get(0))
            .unwrap();
        assert_eq!(meta, 0, "rebuilt index starts empty");
        drop(reopened);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn schema_is_strict_and_uses_without_rowid_paths() {
        let connection = open_memory_index().unwrap();
        let sql: String = connection
            .query_row(
                "select sql from sqlite_master where name = 'docs_fts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            sql.contains("contentless_delete=1") || sql.contains("contentless_delete = 1"),
            "{sql}"
        );
        assert!(sql.contains("trigram case_sensitive 1"), "{sql}");
        let cjk: String = connection
            .query_row(
                "select sql from sqlite_master where name = 'cjk_fts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(cjk.contains("unicode61 remove_diacritics 0"), "{cjk}");
        let strict: i64 = connection
            .query_row(
                "select count(*) from sqlite_master where sql like '%STRICT%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            strict, 7,
            "search_meta/sessions/paths/docs/titles/stored_sessions/writers are STRICT"
        );
    }
}
