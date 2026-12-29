# official-v4 fixtures — 官方 V4 存储格式一致性样例

按官方 dsh-v0.2.3-alpha.4 持久化实现的编码规则构造（构造规则与用途见
`docs/session-v4-conformance.md`），由
`crates/session/session-persistence-jsonl/tests/official_v4_conformance.rs`
读取验证。**目录名是用例名，文件名是规范代际名**（storage 布局要求
`session[.vN].jsonl[.zstd]`），staging 测试会把文件摆进
`<root>/<project-key>/<encoded-session-id>/` 下再走真实读路径。

重新生成（一次性，输出应与提交字节逐字节一致）：

```bash
cargo test -p dsh-session-persistence-jsonl \
  --test official_v4_conformance -- --ignored write_official_fixtures
```
