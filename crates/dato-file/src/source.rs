//! File format adapters: each opens a file as a [`TableProvider`].

pub mod bson;
pub mod csv;
pub mod json;
pub mod parquet;
pub mod xml;

use std::sync::Arc;

use crate::catalog::{SourceRegistry, TableProvider};

/// A registry with every supported file format.
#[must_use]
pub fn default_registry() -> SourceRegistry {
    let mut registry = SourceRegistry::new();
    registry.register("csv", |path| {
        Ok(Arc::new(csv::CsvTableProvider::open(path)?) as Arc<dyn TableProvider>)
    });
    for ext in ["json", "jsonc"] {
        registry.register(ext, |path| {
            Ok(Arc::new(json::JsonTableProvider::open(path)?) as Arc<dyn TableProvider>)
        });
    }
    registry.register("xml", |path| {
        Ok(Arc::new(xml::open(path)?) as Arc<dyn TableProvider>)
    });
    registry.register("parquet", |path| {
        Ok(Arc::new(parquet::open(path)?) as Arc<dyn TableProvider>)
    });
    registry.register("bson", |path| {
        Ok(Arc::new(bson::BsonTableProvider::open(path)?) as Arc<dyn TableProvider>)
    });
    registry
}
