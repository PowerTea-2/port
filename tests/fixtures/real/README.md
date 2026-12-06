# Real Portage output

Captured on a Gentoo machine with `contrib/capture-fixtures.sh` (read-only: `--pretend` only).
Each file has a header (`# portage:`, `# captured:`, `# scenario:`, `# command:`) and is scrubbed
of the host name, user name and home directory. `tests/real_fixtures.rs` parses every file and
compares a summary with `<file>.golden`.

    contrib/capture-fixtures.sh
    UPDATE_GOLDEN=1 cargo test --features test-shims --test real_fixtures
    git diff tests/fixtures/real   # review, then commit

Status: captured 2026-12-07 on Portage 3.0.83 with a non-empty @world plan (reinstall, upgrade, new
slot; the golden lists every parsed entry). Still synthetic: blockers, slot conflicts and failed build
logs (`CAPTURE_BLOCKER`, `CAPTURE_SLOT`, `CAPTURE_BUILDLOG` when one happens).
