//! `port ... | head` must end quietly, never with a panic message.
use std::io::Read;
use std::process::{Command, Stdio};

#[test]
fn closed_pipe_does_not_panic() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_port")).arg("moo").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    drop(child.stdout.take()); // reader goes away immediately
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    let _ = child.wait();
    assert!(!err.contains("panicked") && !err.contains("Broken pipe"), "{err}");
}
