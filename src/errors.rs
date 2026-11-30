use thiserror::Error;

#[derive(Debug, Error)]
pub enum PortError {
    #[error("`{op}` changes the system and requires root privileges.\nRun it through sudo:  sudo port {invocation}")]
    RootRequired { op: String, invocation: String },
    #[error("configuration error: {0}")]
    Config(String),
    #[error("{tool} is not installed (package: {package}). {hint}")]
    ToolMissing {
        tool: String,
        package: String,
        hint: String,
    },
    #[error("eix failed: {0}")]
    Eix(String),
    #[error("invalid selection: {0}")]
    Selection(String),
    #[error("cancelled")]
    Cancelled,
    #[error("no package matched '{0}'")]
    NoMatch(String),
    /// A precondition failed (exit 3): package not installed, missing tool, unusable inputs.
    #[error("{0}")]
    Precondition(String),
    /// Portage output could not be parsed (exit 6); the raw text has been shown.
    #[error("{0}")]
    Parse(String),
}

impl PortError {
    pub fn eix_missing() -> Self {
        PortError::ToolMissing {
            tool: "eix".into(),
            package: "app-portage/eix".into(),
            hint: "Fuzzy package resolution requires it. Install it, or pass a category-qualified atom such as app-editors/neovim.".into(),
        }
    }
}
