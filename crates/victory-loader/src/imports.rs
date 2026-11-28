//! The import-binding types both host stages share: what an unresolved
//! import does when the title calls it, and the identity of one site.
//!
//! This is the portable half of the Windows `thunks` module, split out so
//! the macOS stage (`macos`) can name its stubs the same way; each host
//! stage emits its own machine code for the sites (x86-64 either way —
//! the title's code is x86-64 and macOS runs it under Rosetta 2).

use std::sync::atomic::AtomicU64;

/// What an unimplemented import does when called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnimplementedPolicy {
    /// Log, break into an attached debugger, then abort. The default:
    /// silently continuing usually crashes later and further from the cause.
    #[default]
    Trap,
    /// Log once per import and return 0. Useful to push through bring-up.
    ReturnZero,
}

/// Identifies one unresolved import. Leaked: lives as long as the process.
#[derive(Debug)]
pub struct ImportSite {
    pub dll: String,
    pub symbol: String,
    pub policy: UnimplementedPolicy,
    pub calls: AtomicU64,
}
