//! The engine-neutral data layer: the contracts every engine implements (an Abstract Factory per
//! engine, [`DatabaseProvider`], producing a family of driver, catalogue reader, scripter and plan
//! reader), and the machinery built once on top of them: sessions, the executor, the connection
//! manager, result identity, grid write-back, completion, error translation and the shared
//! information-schema, scripting and plan helpers engines reuse.

pub mod admin;
pub mod cancel;
pub mod completion;
pub mod connection_import;
pub mod connection_setup;
pub mod debugger;
pub mod diagnostics;
pub mod driver;
pub mod errors;
pub mod identity;
pub mod information_schema;
pub mod jobs;
pub mod manager;
pub mod mcp_exec;
pub mod messages;
pub mod monitor;
pub mod plan;
pub mod prerequisites;
pub mod provider;
pub mod registry;
pub mod scripting;
pub mod session;
pub mod text_search;
pub mod writer;

#[cfg(test)]
pub(crate) mod testing;

pub use diagnostics::{DbExceptionTranslator, DetailedErrorTranslator, TranslatorChain};
pub use driver::*;
pub use manager::{ConnectionEvent, ConnectionListener, ConnectionManager};
pub use plan::{PlanStatement, PlanStep, StatementPlanReader, build_plan_tree};
pub use provider::*;
pub use registry::ProviderRegistry;
pub use scripting::ScripterTemplate;
pub use session::{CursorBatch, Session, SessionStateListener, SideConnection};
