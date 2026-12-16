//! UI-agnostic progress reporting for the launch pipeline.
//!
//! Both frontends use the same core launch code:
//! - the Tauri command wraps an `AppHandle` emit into this callback;
//! - the native egui launcher wraps an `mpsc` channel sender into it.

/// Callback invoked with `(percent, message)` during launch.
pub type ProgressFn<'a> = &'a (dyn Fn(u32, &str) + Send + Sync);
