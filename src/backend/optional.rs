//! Optional Gentoo tooling, detected at runtime.
use crate::errors::PortError;
use crate::runner::executor::Executor;

pub struct ToolInfo {
    pub program: &'static str,
    pub package: &'static str,
    pub purpose: &'static str,
}

pub const TOOLS: &[ToolInfo] = &[
    ToolInfo { program: "emerge", package: "sys-apps/portage", purpose: "package management (required)" },
    ToolInfo { program: "emaint", package: "sys-apps/portage", purpose: "repository sync and database checks" },
    ToolInfo { program: "eix", package: "app-portage/eix", purpose: "fast search and fuzzy package resolution" },
    ToolInfo { program: "eix-update", package: "app-portage/eix", purpose: "refresh the eix index" },
    ToolInfo { program: "equery", package: "app-portage/gentoolkit", purpose: "dependencies, USE flags, file ownership" },
    ToolInfo { program: "eclean-dist", package: "app-portage/gentoolkit", purpose: "distfile cleanup" },
    ToolInfo { program: "eclean-pkg", package: "app-portage/gentoolkit", purpose: "binary package cleanup" },
    ToolInfo { program: "emlop", package: "app-portage/emlop", purpose: "transaction history with durations" },
    ToolInfo { program: "eselect", package: "app-admin/eselect", purpose: "Gentoo news" },
];

pub fn package_for(program: &str) -> &'static str {
    TOOLS
        .iter()
        .find(|t| t.program == program)
        .map(|t| t.package)
        .unwrap_or("(unknown)")
}

pub fn require_tool(exec: &Executor, program: &str, hint: &str) -> Result<(), PortError> {
    if exec.which(program).is_some() {
        Ok(())
    } else {
        Err(PortError::ToolMissing {
            tool: program.to_string(),
            package: package_for(program).to_string(),
            hint: hint.to_string(),
        })
    }
}
