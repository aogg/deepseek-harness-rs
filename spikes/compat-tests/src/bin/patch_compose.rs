//! Read one patch-layer set from stdin as JSON
//! `{"layers": [[{...patch}, ...], ...]}` and print the composed entry list
//! (`dsh_app_boot::compose_entries`) as JSON — the same call `boot()` makes.
//! Used by run_patch_crosscheck.py to diff the Rust composition against the
//! official TS `applyEntryPatches` on identical inputs.

use std::io::Read;

use dsh_app_boot::compose_entries;

fn main() {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .expect("read stdin");
    let input: serde_json::Value =
        serde_json::from_str(&text).expect("input must be a JSON object");
    let layers_json = input
        .get("layers")
        .and_then(serde_json::Value::as_array)
        .expect("input.layers must be an array of patch layers")
        .clone();
    let mut layers = Vec::new();
    for (index, layer) in layers_json.iter().enumerate() {
        let patches = layer
            .as_array()
            .unwrap_or_else(|| panic!("layers[{index}] must be an array"));
        let mut converted = Vec::new();
        for patch in patches {
            let map = patch
                .as_object()
                .unwrap_or_else(|| panic!("every patch must be an object"));
            let mut options = indexmap::IndexMap::new();
            for (key, value) in map {
                options.insert(key.clone(), value.clone());
            }
            converted.push(options);
        }
        layers.push(converted);
    }
    let entries = compose_entries(&layers).expect("compose_entries must succeed");
    println!(
        "{}",
        serde_json::to_string(&entries).expect("entries serialize")
    );
}
