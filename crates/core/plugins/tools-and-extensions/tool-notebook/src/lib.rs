//! `tool_notebook` L2 plugin: the `NotebookEdit` built-in tool.
//!
//! Jupyter notebooks are JSON cell documents, so exact-text replacement is a
//! poor fit: one escaping mistake corrupts the whole file. This crate is the
//! single front door for `.ipynb` edits. It addresses one cell by its nbformat
//! cell id, falling back to a `cell-N` index, and applies replace, insert or
//! delete while preserving the document's encoding and line endings.
//!
//! The write path goes through the canonical [`fs_contracts::FileSystemService`]
//! with an in-call version check, so a concurrent change is rejected instead of
//! merged. Directory authorization belongs to the permission module. KIA
//! preflight, content-level rule matching, observer backfill and duplicate
//! folding are known gaps recorded in the design.

mod descriptor;
mod notebook;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use notebook::{
    NOTEBOOK_EDIT_DESCRIPTION, NOTEBOOK_EDIT_SEARCH_HINT, NOTEBOOK_EDIT_TOOL_NAME, NotebookCell,
    NotebookCellType, NotebookEditMode, NotebookEditOptions,
};
pub use plugin::{
    Activation, Factory, NotebookEditConfig, NotebookEditPlugin, NotebookEditPluginError,
};
