//! The Serum 2 adapter, still incomplete: it takes a `.SerumPreset` file
//! apart and decodes its settings, and no command reads one yet.
//!
//! Serum has no public format specification. The facts come from open
//! tools and from files saved by Serum, restated in our own words. Each
//! names the builds it was read from.

mod container;
mod tree;

pub use container::{Container, read_header};
pub use tree::{Value, read_settings};
