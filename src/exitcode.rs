//! Exit codes `port` itself returns. A failing Portage child keeps its own exit status.
pub const OK: i32 = 0;
pub const GENERIC: i32 = 1;
/// Bad arguments, contradictory flags, invalid configuration.
pub const USAGE: i32 = 2;
/// Package not installed, missing tool, insufficient permissions.
pub const PRECONDITION: i32 = 3;
pub const CANCELLED: i32 = 4;
/// A queue ran and at least one item failed.
pub const PARTIAL: i32 = 5;
/// `emerge --pretend` output could not be parsed; raw output was shown.
pub const PARSE: i32 = 6;
