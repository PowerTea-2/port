# Real Portage output

Captured on a Gentoo machine with `contrib/capture-fixtures.sh` (read-only: `--pretend` only).
Each file has a header (`# portage:`, `# captured:`, `# scenario:`, `# command:`) and is scrubbed
of the host name, user name and home directory. `tests/real_fixtures.rs` parses every file and
compares a summary with `<file>.golden`.

    contrib/capture-fixtures.sh
    UPDATE_GOLDEN=1 cargo test --features test-shims --test real_fixtures
    git diff tests/fixtures/real   # review, then commit

Status: empty until the first capture is committed. Everything else in the test suite uses
mock `emerge`/`eix` and synthetic fixtures (`tests/fixtures/*.txt`, `tests/fixtures/buildfail/`).
