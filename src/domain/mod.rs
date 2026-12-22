//! Типы предметной области. Чистая логика: не зависит от `rmcp`, `axum`, `reqwest`.

pub mod article;
pub mod case_number;
pub mod court_name;
pub mod dates;
pub mod dicts;
pub mod error;
pub mod ids;
pub mod model;
pub mod query;
pub mod resolve;
pub mod section;
pub mod words;

pub use case_number::{
    case_number_key, case_numbers_match, normalize_case_number, user_case_number,
};
pub use dicts::{Dicts, Lookup};
pub use error::{ErrorCode, Priority, ResponseClass, ToolError, UpstreamError};
pub use ids::{DocId, DocLocator, DocRef, EntityId, EntityKind, EntityRef};
pub use model::*;
pub use query::{SearchRequest, SiteQuery};
pub use resolve::{RawFilters, resolve_filters};
pub use section::{FilterKind, Section};
