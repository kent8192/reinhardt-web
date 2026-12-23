//! Core framework types and utilities module.
//!
//! This module provides access to core types, exception handling,
//! signals, macros, security utilities, and validators.
//!
//! # Examples
//!
//! ```rust,ignore
//! # #[cfg(feature = "core")]
//! use reinhardt::core::exception::Error;
//! # #[cfg(feature = "core")]
//! use reinhardt::core::signals::{Signal, SignalName};
//! ```

#[cfg(feature = "core")]
pub use reinhardt_core::*;
