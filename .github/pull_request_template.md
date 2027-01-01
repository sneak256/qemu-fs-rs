## Summary

<!-- What changed and why? Link related issues. -->

## Tests run

- [ ] `cargo check --all-targets --locked`
- [ ] `cargo test --release --locked`
- [ ] `python3 tests/test_all.py`
- [ ] `python3 tests/test_external.py --require-tools` (when external tools are installed)

<!-- Paste relevant test counts or tool output if not obvious. -->

## Checklist

- [ ] Added or updated regression tests for behavior changes
- [ ] Updated `README.md`, `README.zh-CN.md`, `docs/limitations*.md`, and `CHANGELOG.md` where needed
- [ ] Checked that new format handling fails cleanly on malformed input (no panic, no huge allocation)
- [ ] Kept new dependencies, bundled fixtures, and ported code license-compatible (see `LICENSE` / `NOTICE`)
- [ ] No private images, credentials, or other sensitive data included
