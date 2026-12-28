//! Rhai scripting: a sandboxed engine, entry expressions and text templates.
//!
//! Rhai is lcmd's language for user-written expressions and scripts. This module is
//! GLib-free; the app injects what core cannot do itself (local time, through a
//! [`TimeFormatter`]).
//!
//! - [`ScriptEngine`]: one sandboxed `rhai::Engine` (no file, network or process
//!   access, no `eval`, no modules, `print`/`debug` discarded, strict variables,
//!   [`ScriptLimits`]). Cheap to clone and `Send + Sync`; compiled scripts keep a
//!   reference to it.
//! - [`Expression`]: one compiled expression evaluated for an entry (filters, colour
//!   rules, sort keys). The entry API (variables `name`, `ext`, `size`, …, the
//!   `entry["key"]` indexer and the helper functions) is documented in
//!   `docs/SCRIPTING.md`.
//! - [`Template`]: text with `{ expression }` placeholders (custom columns), with a
//!   typed [`SortValue`].

mod api;
mod complete;
mod error;
mod highlight;
mod registry;
mod template;
pub mod user;
use lcmd_vfs::time;

use std::fmt;
use std::sync::Arc;

use crate::plugin_fields::FieldStore;

use rhai::packages::{
    BasicArrayPackage, BasicMapPackage, BasicMathPackage, BitFieldPackage, CorePackage,
    LogicPackage, MoreStringPackage, Package,
};

pub use api::{ENTRY_VARIABLES, EntryArg};
pub(crate) use api::{NAIVE_DATE_PATTERN, ScriptMedia, naive_civil};
pub use complete::{
    Completions, EntrySample, Item, ItemKind, completions, completions_with, highlight_mask,
    highlight_template, mask_completions, mask_completions_with, mask_expressions,
    template_completions, template_expressions,
};
pub use error::{ScriptError, ScriptLimit, SourcePosition};
pub use highlight::{Token, TokenKind, highlight};
pub use registry::{Context, ValueType};
pub(crate) use template::find_closing;
pub use template::{Expression, SortValue, Template};
pub use time::{CivilTime, DEFAULT_TIME_PATTERN, TimeFormatter, Utc, format_civil, format_time};

/// Sandbox limits of a [`ScriptEngine`]. A script that exceeds one stops with
/// [`ScriptError::Limit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Operations per evaluation (one placeholder or expression); stops endless loops.
    pub max_operations: u64,
    /// Bytes of a string value.
    pub max_string_size: usize,
    pub max_array_size: usize,
    pub max_map_size: usize,
    /// Nested function calls (recursion).
    pub max_call_levels: usize,
    /// Nesting of expressions at the top level and inside functions.
    pub max_expr_depth: usize,
    pub max_function_expr_depth: usize,
    /// Variables alive at the same time.
    pub max_variables: usize,
    /// Functions a script may define.
    pub max_functions: usize,
}

impl ScriptLimits {
    /// The limits of user command scripts ([`user::UserScript`]): a script is
    /// a whole program, not one expression per file, and it may hold the
    /// output of a program (up to [`user::OUTPUT_LIMIT`] per stream), so the
    /// limits are higher than for expressions. A wall-clock limit applies
    /// too ([`user::RunOptions::time_limit`]).
    #[must_use]
    pub const fn user_command() -> Self {
        Self {
            max_operations: 5_000_000,
            max_string_size: 2 * user::OUTPUT_LIMIT,
            max_array_size: 1_000_000,
            max_map_size: 10_000,
            max_call_levels: 32,
            max_expr_depth: 64,
            max_function_expr_depth: 32,
            max_variables: 1_024,
            max_functions: 128,
        }
    }
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            max_operations: 50_000,
            max_string_size: 64 * 1024,
            max_array_size: 10_000,
            max_map_size: 1_000,
            max_call_levels: 16,
            max_expr_depth: 64,
            max_function_expr_depth: 32,
            max_variables: 256,
            max_functions: 32,
        }
    }
}

pub(crate) struct EngineInner {
    pub(crate) engine: rhai::Engine,
    pub(crate) formatter: Arc<dyn TimeFormatter>,
    limits: ScriptLimits,
}

/// A sandboxed Rhai engine with lcmd's script API.
#[derive(Clone)]
pub struct ScriptEngine {
    pub(crate) inner: Arc<EngineInner>,
}

impl ScriptEngine {
    /// An engine with the default limits and UTC times.
    pub fn new() -> Self {
        Self::with_options(ScriptLimits::default(), Arc::new(Utc))
    }

    /// An engine with `limits` that formats times through `formatter` (the app passes
    /// one for local time).
    pub fn with_options(limits: ScriptLimits, formatter: Arc<dyn TimeFormatter>) -> Self {
        Self::build(limits, formatter, None)
    }

    /// As [`Self::with_options`], where `entry["plugin.…"]` gives what
    /// `fields` has read so far.
    pub fn with_values(
        limits: ScriptLimits,
        formatter: Arc<dyn TimeFormatter>,
        fields: Arc<FieldStore>,
    ) -> Self {
        Self::build(limits, formatter, Some(fields))
    }

    fn build(
        limits: ScriptLimits,
        formatter: Arc<dyn TimeFormatter>,
        fields: Option<Arc<FieldStore>>,
    ) -> Self {
        let engine = base_engine(limits, &formatter, fields);
        Self {
            inner: Arc::new(EngineInner {
                engine,
                formatter,
                limits,
            }),
        }
    }

    pub fn limits(&self) -> ScriptLimits {
        self.inner.limits
    }

    pub fn time_formatter(&self) -> &Arc<dyn TimeFormatter> {
        &self.inner.formatter
    }

    /// Formats `time` with a strftime-style `pattern` (see [`format_civil`]) through
    /// this engine's time formatter.
    pub fn format_time(&self, time: std::time::SystemTime, pattern: &str) -> String {
        format_time(&*self.inner.formatter, time, pattern)
    }
}

/// The sandboxed Rhai engine every script runs on: the core, logic, math, string,
/// array and map packages only (no file, network, process or time access, no
/// modules), `eval` disabled, `print`/`debug` discarded, strict variables, the
/// `limits` and the entry API. Expressions use it as it is; user command scripts
/// add their functions to their own instance ([`user`]), never to this one.
pub(crate) fn base_engine(
    limits: ScriptLimits,
    formatter: &Arc<dyn TimeFormatter>,
    fields: Option<Arc<FieldStore>>,
) -> rhai::Engine {
    let mut engine = rhai::Engine::new_raw();
    for package in [
        CorePackage::new().as_shared_module(),
        LogicPackage::new().as_shared_module(),
        BasicMathPackage::new().as_shared_module(),
        BitFieldPackage::new().as_shared_module(),
        MoreStringPackage::new().as_shared_module(),
        BasicArrayPackage::new().as_shared_module(),
        BasicMapPackage::new().as_shared_module(),
    ] {
        engine.register_global_module(package);
    }
    // The core package's `sleep` blocks the thread without counting operations:
    // a column or a script could hang a listing or outlive Cancel. Modules
    // registered later win, so this one replaces it with an error.
    let mut no_sleep = rhai::Module::new();
    no_sleep.set_native_fn(
        "sleep",
        |_: rhai::INT| -> Result<(), Box<rhai::EvalAltResult>> {
            // Translators: an error of a script that called `sleep`; keep `sleep`.
            Err(crate::i18n::gettext("sleep is not available").into())
        },
    );
    no_sleep.set_native_fn(
        "sleep",
        |_: rhai::FLOAT| -> Result<(), Box<rhai::EvalAltResult>> {
            // Translators: an error of a script that called `sleep`; keep `sleep`.
            Err(crate::i18n::gettext("sleep is not available").into())
        },
    );
    engine.register_global_module(no_sleep.into());
    engine
        .set_max_operations(limits.max_operations)
        .set_max_string_size(limits.max_string_size)
        .set_max_array_size(limits.max_array_size)
        .set_max_map_size(limits.max_map_size)
        .set_max_call_levels(limits.max_call_levels)
        .set_max_expr_depths(limits.max_expr_depth, limits.max_function_expr_depth)
        .set_max_variables(limits.max_variables)
        .set_max_functions(limits.max_functions)
        .set_strict_variables(true)
        .on_print(|_| {})
        .on_debug(|_, _, _| {});
    // `eval` would compile code at run time, outside the limits on compiled code.
    engine.disable_symbol("eval");
    let _ = api::register(&mut engine, formatter, fields);
    engine
}

impl Default for ScriptEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ScriptEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScriptEngine")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
