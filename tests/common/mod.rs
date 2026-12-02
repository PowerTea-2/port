#![allow(dead_code)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Writes an executable script. The file is written by a short-lived child process, so this test
/// process never holds a writable descriptor to it: otherwise a fork in a parallel test thread can
/// inherit that descriptor and exec of the script fails with ETXTBSY ("Text file busy").
pub fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::io::Write;
    let p = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\" && mv -f \"$1\" \"$2\"", "sh"])
        .arg(&tmp)
        .arg(&p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
    assert!(child.wait().unwrap().success(), "writing {}", p.display());
    debug_assert!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o111 != 0);
    p
}

pub const EIX_XML: &str = r#"<?xml version="1.0"?>
<eixdump version="2">
<category name="app-editors">
<package name="neovim"><description>Modern Vim-based text editor</description>
<version id="0.10.0" keywords="~amd64" repository="gentoo"/></package>
<package name="vim"><description>Highly configurable text editor</description>
<version id="9.1.0" keywords="amd64" repository="gentoo"/></package>
<package name="gvim"><description>Graphical Vim editor</description>
<version id="9.1.0" keywords="amd64" repository="gentoo"/></package>
</category>
<category name="www-client">
<package name="firefox"><description>Mozilla Firefox</description>
<version id="130.0" keywords="amd64" repository="gentoo"/></package>
</category>
</eixdump>"#;

/// A bin dir with a fake `eix` that prints the fixture (and records its arguments).
pub fn fake_eix(dir: &Path) {
    let fx = dir.join("fixture.xml");
    std::fs::write(&fx, EIX_XML).unwrap();
    write_script(
        dir,
        "eix",
        &format!("echo \"$@\" >> '{}/eix.args'\n/bin/cat '{}'", dir.display(), fx.display()),
    );
}

/// Scripted answers for prompts; `.1` records every question and message, in order.
pub struct Script(pub std::collections::VecDeque<String>, pub Vec<String>);

impl port_cli::resolver::selection::Prompter for Script {
    fn ask(&mut self, q: &str) -> std::io::Result<Option<String>> {
        self.1.push(q.to_string());
        Ok(self.0.pop_front())
    }
    fn say(&mut self, s: &str) {
        self.1.push(s.to_string());
    }
}

/// `answers(&["y", "2"])`: the next prompts get these replies, then end of input.
pub fn answers(a: &[&str]) -> Script {
    Script(a.iter().map(|s| s.to_string()).collect(), Vec::new())
}
