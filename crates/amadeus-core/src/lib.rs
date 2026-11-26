pub mod backend;
pub mod core;

pub use backend::{BackendError, BackendEvent, BoxFuture, DialogueBackend};
pub use core::{CoreBackend, CoreHooks, build_system_prompt, windowed_history};
