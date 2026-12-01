# port performance measurements

Not measured yet on a Gentoo machine. Generate this file with:

    cargo build --release
    contrib/perf.sh            # needs app-benchmarks/hyperfine; read-only

The table compares, on the same machine and run:
- the external tools port used to call (`equery belongs`, `equery depends`) with the native vdb
  readers that replace them (`port belongs`, `port why`): the before/after for Phase 1.2/1.3;
- `portageq envvar` one variable per call against one batched `-v` call;
- the slow preflight tools (`glsa-check`, `eselect news`), which are now cached by input key.

For start-up, run the dashboard with timing on and press Esc:

    PORT_TIMING=1 ./target/release/port

stderr shows `first frame drawn` (budget: under 50 ms with a warm cache), each background check,
and, for every external command port runs, `[timing] external <ms> <command>`.
