//! Error vocabulary and Python-compatible error type names.
//!
//! The Python oracle raises `KernelError`, `UnknownVerbError` (subclass of
//! `KernelError`), built-in `ValueError`/`TypeError`, and the internal
//! `LedgerJournalCorrupt` exception. The Rust core carries all of them in one
//! enum so every module shares a single `Result` type, and exposes the exact
//! Python class name for scenario error results.

use std::fmt;

/// Unified error type for the GKH Rust core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelError {
    /// Python `grounded_kernel.errors.KernelError`.
    Kernel(String),
    /// Python `grounded_kernel.errors.UnknownVerbError`.
    UnknownVerb(String),
    /// Python built-in `ValueError`.
    Value(String),
    /// Python built-in `TypeError`.
    Type(String),
    /// Python `grounded_kernel.ledger.LedgerJournalCorrupt`.
    LedgerJournalCorrupt(String),
}

impl KernelError {
    pub fn kernel(message: impl Into<String>) -> Self {
        Self::Kernel(message.into())
    }

    pub fn unknown_verb(message: impl Into<String>) -> Self {
        Self::UnknownVerb(message.into())
    }

    pub fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        Self::Type(message.into())
    }

    pub fn ledger_journal_corrupt(message: impl Into<String>) -> Self {
        Self::LedgerJournalCorrupt(message.into())
    }

    /// Error message text (Python `str(exc)`).
    pub fn message(&self) -> &str {
        match self {
            Self::Kernel(message)
            | Self::UnknownVerb(message)
            | Self::Value(message)
            | Self::Type(message)
            | Self::LedgerJournalCorrupt(message) => message,
        }
    }

    /// Exact Python exception class name for scenario error results.
    pub fn error_type_name(&self) -> &'static str {
        match self {
            Self::Kernel(_) => "KernelError",
            Self::UnknownVerb(_) => "UnknownVerbError",
            Self::Value(_) => "ValueError",
            Self::Type(_) => "TypeError",
            Self::LedgerJournalCorrupt(_) => "LedgerJournalCorrupt",
        }
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for KernelError {}

pub type Result<T> = std::result::Result<T, KernelError>;
