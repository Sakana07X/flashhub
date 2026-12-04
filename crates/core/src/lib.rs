//! im-hub 领域核心：配置、模型、存储。
//! 不依赖任何 Web 框架，供 server / desktop / cli 共用。

pub mod config;
pub mod model;
pub mod store;

pub use config::Config;
pub use model::{Judgement, Media, Message, Segment};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
