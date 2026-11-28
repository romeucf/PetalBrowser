//! Local translation worker protocol and process supervision.
#![forbid(unsafe_code)]

mod model;
mod process;
mod protocol;
mod supervisor;

pub use model::{GemmPrecision, ModelLayout};
pub use protocol::MAX_TRANSLATION_BYTES;
pub use supervisor::{
    ExitReport, FORCE_EXIT_AFTER, IDLE_EXIT_AFTER, Priority, RequestId, SubmitError,
    TranslationError, TranslationResult, TranslationSupervisor,
};
