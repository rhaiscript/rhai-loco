#![doc = include_str!("../README.md")]

mod script;

#[cfg(test)]
mod tests;

use ::serde::{de::DeserializeOwned, Deserialize, Serialize};
use axum::{extract::FromRequestParts, http::request::Parts, Extension, Router as AxumRouter};
use loco_rs::app::{AppContext, Initializer};
use loco_rs::prelude::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Debug,
    fs::read_dir,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
};
use tracing::{debug, info, trace, trace_span};

// Re-export useful Rhai types and functions.
use rhai::module_resolvers::FileModuleResolver;
pub use rhai::serde::{from_dynamic, to_dynamic};
pub use rhai::*;
use script::{select_path, Script};
pub use tera::{
    self, Context as TeraContext, Error as TeraError, Function, Kwargs, Map as TeraMap,
    State as TeraState, Tera, TeraResult, Value as TeraValue,
};

/// Type alias for `Result<T, Box<EvalAltResult>>`.
pub type RhaiResult<T> = std::result::Result<T, Box<EvalAltResult>>;

/// Target namespace path for logging.
///
/// Notice that this is changed to start with the `loco_rs` crate in order for script logs to be
/// visible under Loco.
pub const ROOT: &str = "loco_rs::scripting::rhai_script";

/// Directory containing Rhai scripts.
pub const SCRIPTS_DIR: &'static str = "assets/scripts";

/// Directory containing Rhai scripts for Tera filters.
pub const FILTER_SCRIPTS_DIR: &'static str = "assets/scripts/tera/filters";

/// Global Rhai [`Engine`] instance for scripts evaluation.
pub static ENGINE: OnceLock<Engine> = OnceLock::new();

/// Global Rhai [`Engine`] instance for filter scripts evaluation.
pub static FILTERS_ENGINE: OnceLock<Engine> = OnceLock::new();

/// Global `RhaiScript` instance for scripts evaluation.
pub static RHAI_SCRIPT: OnceLock<RhaiScript> = OnceLock::new();

/// Error message for script file not found.
const SCRIPT_FILE_NOT_FOUND: &str = "script file not found";

/// Type that wraps a scripting engine for use in [`Axum`][axum] handlers.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct ScriptingEngine<E>(pub E);

impl<E> ScriptingEngine<E> {
    /// Creates a new [`ScriptingEngine`] that wraps the given scripting engine
    #[inline(always)]
    #[must_use]
    pub fn new(engine: E) -> Self {
        Self(engine)
    }
}

impl<E> From<E> for ScriptingEngine<E> {
    fn from(inner: E) -> Self {
        Self::new(inner)
    }
}

impl<S, E> FromRequestParts<S> for ScriptingEngine<E>
where
    S: Send + Sync,
    E: Clone + Send + Sync + 'static,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        let Extension(tl): Extension<Self> = Extension::from_request_parts(parts, state)
            .await
            .expect("Scripting layer missing. Is it installed?");

        Ok(tl)
    }
}

/// A scripting engine based on [`Rhai`](https://rhai.rs).
#[derive(Debug, Clone)]
pub struct RhaiScript {
    /// Path to the directory containing Rhai scripts.
    scripts_path: Arc<PathBuf>,
    /// Cache of compiled Rhai scripts.
    cache: Arc<RwLock<HashMap<PathBuf, Arc<Script>>>>,
}

impl RhaiScript {
    /// File extension for Rhai scripts.
    pub const SCRIPTS_EXT: &'static str = "rhai";

    /// Get a new [`RhaiScript`] instance.
    ///
    /// The methods [`new`][`RhaiScript::new`] or [`new_with_setup`][`RhaiScript::new_with_setup`] must be called first.
    ///
    /// # Panics
    ///
    /// Panics if called before [`new`][`RhaiScript::new`] or [`new_with_setup`][`RhaiScript::new_with_setup`].
    #[inline(always)]
    pub fn get_instance() -> Self {
        RHAI_SCRIPT.get().unwrap().clone()
    }

    /// Create a new [`RhaiScript`] instance.
    ///
    /// This method can only be called once. A Rhai [`Engine`] instance is created and shared globally.
    ///
    /// # Panics
    ///
    /// Panics if called more than once.
    ///
    /// # Errors
    ///
    /// Error if the scripts directory does not exist.
    #[inline(always)]
    pub fn new(scripts_path: impl Into<PathBuf>) -> Result<Self> {
        Self::new_with_setup(scripts_path, |_| {})
    }

    /// Create a new [`RhaiScript`] instance with custom setup.
    ///
    /// This method can only be called once. A Rhai [`Engine`] instance is created and shared globally.
    ///
    /// # Panics
    ///
    /// Panics if called more than once.
    ///
    /// # Errors
    ///
    /// Error if the scripts directory does not exist.
    pub fn new_with_setup(
        scripts_path: impl Into<PathBuf>,
        setup: impl FnOnce(&mut Engine),
    ) -> Result<Self> {
        let scripts_path = scripts_path.into();

        if !scripts_path.exists() {
            return Err(Error::string(&format!(
                "missing scripts directory: `{}`",
                scripts_path.to_string_lossy()
            )));
        }

        let mut engine = Engine::new();

        let mut resolver = FileModuleResolver::new_with_path(SCRIPTS_DIR);
        resolver.enable_cache(false);

        engine
            .set_module_resolver(resolver)
            .on_print(|message| info!(target: ROOT, message))
            .on_debug(
                |message, source, pos| debug!(target: ROOT, ?message, source, position = ?pos),
            );

        setup(&mut engine);

        ENGINE
            .set(engine)
            .expect("`RhaiScript::new` or `RhaiScript::new_with_setup` can be called only once.");

        RHAI_SCRIPT
            .set(Self {
                scripts_path: Arc::new(scripts_path),
                cache: Arc::new(RwLock::new(HashMap::new())),
            })
            .unwrap();

        Ok(Self::get_instance())
    }

    /// Get a reference to the Rhai [`Engine`].
    #[inline(always)]
    #[must_use]
    pub fn engine(&self) -> &Engine {
        ENGINE.get().unwrap()
    }

    /// Convert a [Rhai error][EvalAltResult] to a [Loco error][Result].
    ///
    /// If the error is a [runtime error][EvalAltResult::ErrorRuntime],
    /// it is converted using the provided closure.
    ///
    /// Otherwise, the error is converted via [`Error::msg`].
    pub fn convert_runtime_error<T>(
        &self,
        err: Box<EvalAltResult>,
        converter: impl FnOnce(String) -> Result<T>,
    ) -> Result<T> {
        match *err {
            EvalAltResult::ErrorRuntime(r, _) => converter(r.to_string()),
            e => Err(Error::msg(e)),
        }
    }

    /// Run a script if it exists.
    ///
    /// Return `Value::Null` if the script does not exist.
    ///
    /// # Errors
    ///
    /// * Error if there is a syntax error during compilation.
    /// * Error if there is an error during script evaluation.
    #[inline(always)]
    pub fn run_script_if_exists(
        &self,
        script_file: &str,
        data: &mut (impl Serialize + DeserializeOwned + Debug),
        fn_name: &str,
        args: impl FuncArgs,
    ) -> RhaiResult<Value> {
        self.run_script(script_file, data, fn_name, args)
            .or_else(|err| match *err {
                EvalAltResult::ErrorSystem(s, e)
                    if s == SCRIPT_FILE_NOT_FOUND && e.to_string() == script_file =>
                {
                    Ok(Value::Null)
                }
                _ => Err(err),
            })
    }

    /// Run a script.
    ///
    /// # Errors
    ///
    /// * Error if the script file does not exist.
    /// * Error if there is a syntax error during compilation.
    /// * Error if there is an error during script evaluation.
    #[inline(always)]
    pub fn run_script(
        &self,
        script_file: &str,
        data: &mut (impl Serialize + DeserializeOwned + Debug),
        fn_name: &str,
        args: impl FuncArgs,
    ) -> RhaiResult<Value> {
        self.run_script_with_scope(script_file, &mut Scope::new(), data, fn_name, args)
    }

    /// Run a script with a caller-provided scope.
    ///
    /// An empty `fn_name` evaluates the script file directly.
    ///
    /// # Errors
    ///
    /// * Error if the script file does not exist.
    /// * Error if there is a syntax error during compilation.
    /// * Error if there is an error during script evaluation.
    #[inline(always)]
    pub fn run_script_with_scope(
        &self,
        script_file: &str,
        scope: &mut Scope,
        data: &mut (impl Serialize + DeserializeOwned + Debug),
        fn_name: &str,
        args: impl FuncArgs,
    ) -> RhaiResult<Value> {
        let mut this_ptr = to_dynamic(&*data).unwrap();

        let result = self
            .run_script_raw::<Dynamic>(script_file, scope, Some(&mut this_ptr), fn_name, args)
            .map(|value| from_dynamic(&value).unwrap());

        *data = from_dynamic(&this_ptr).unwrap();

        result
    }

    /// Run a script with a caller-provided `scope` and optional `this_ptr`.
    ///
    /// An empty `fn_name` evaluates the script file directly and does not bind `this_ptr`.
    ///
    /// # Errors
    ///
    /// * Error if the script file does not exist.
    /// * Error if there is a syntax error during compilation.
    /// * Error if there is an error during script evaluation.
    pub fn run_script_raw<T: Variant + Clone>(
        &self,
        script_file: impl AsRef<Path>,
        scope: &mut Scope,
        this_ptr: Option<&mut Dynamic>,
        fn_name: &str,
        args: impl FuncArgs,
    ) -> RhaiResult<T> {
        let script_file = script_file.as_ref();
        let script_name = script_file.to_string_lossy();
        let path =
            if script_file.is_absolute() || script_file.starts_with(self.scripts_path.as_path()) {
                script_file.to_path_buf()
            } else {
                self.scripts_path.join(script_file)
            };
        let script_path = select_path(path).map_err(|err| {
            EvalAltResult::ErrorSystem(
                format!("cannot resolve script file '{script_name}'"),
                err.into(),
            )
        })?;

        let _ = trace_span!("run_script").enter();

        if let Err(err) = std::fs::metadata(&script_path) {
            if err.kind() == std::io::ErrorKind::NotFound {
                debug!(target: ROOT, script = script_path.to_string_lossy().as_ref(), message = SCRIPT_FILE_NOT_FOUND);
                return Err(EvalAltResult::ErrorSystem(
                    SCRIPT_FILE_NOT_FOUND.to_string(),
                    script_name.into_owned().into(),
                )
                .into());
            }
            return Err(EvalAltResult::ErrorSystem(
                format!("cannot access script file '{}'", script_path.display()),
                err.into(),
            )
            .into());
        }

        let mut cache = self.cache.write().unwrap();

        let script = if let Some(script) = cache.get(&script_path) {
            Arc::clone(script)
        } else {
            let script = Arc::new(Script::load(self.engine(), &script_path)?);
            cache.insert(script_path.clone(), Arc::clone(&script));
            script
        };
        drop(cache);

        if fn_name.is_empty() {
            return script.eval::<T>(self.engine(), scope);
        }

        let source = script.source();
        debug!(fn_name, ?this_ptr, source, "Rhai: call function");

        let options = match this_ptr {
            Some(this) => CallFnOptions::new().bind_this_ptr(this),
            None => CallFnOptions::new(),
        };

        let result = script
            .call::<T>(self.engine(), options, scope, fn_name, args)
            .map_err(|err| match *err {
                EvalAltResult::ErrorInFunctionCall(f, _, e, Position::NONE) if f == fn_name => e,
                _ => err,
            });

        debug!(error = ?result.as_ref().err(), fn_name, source, "Rhai: function returns");

        result
    }

    /// Register Tera filters from Rhai scripts on a raw [`Tera`] instance.
    ///
    /// If the Tera i18n function `t` is provided, it is also registered into the Rhai [`Engine`]
    /// for use in filter scripts.
    ///
    /// # Errors
    ///
    /// * Error if the filter scripts directory does not exist.
    /// * Error if there is a syntax error in any script during compilation.
    pub fn register_tera_filters(
        tera: &mut Tera,
        scripts_path: impl AsRef<Path>,
        engine_setup: impl FnOnce(&mut Engine),
        i18n: Option<impl Function<TeraResult<TeraValue>> + 'static>,
    ) -> Result<()> {
        let path = scripts_path.as_ref();

        if !path.exists() {
            return Err(Error::string(&format!(
                "missing scripts directory: `{}`",
                path.to_string_lossy()
            )));
        }

        let span = trace_span!("register_filters", dir = ?path);
        let _ = span.enter();

        let engine = FILTERS_ENGINE.get_or_init(|| {
            let mut engine = Engine::new();

            engine_setup(&mut engine);

            engine
                .on_print(|message| info!(target: ROOT, message))
                .on_debug(
                    |message, source, pos| debug!(target: ROOT, ?message, source, position = ?pos),
                );

            if let Some(i18n) = i18n {
                let i18n = Arc::new(i18n);

                let t = i18n.clone();
                engine.register_fn("t", move |args: Map| -> RhaiResult<Dynamic> {
                    let map: HashMap<String, Value> = args
                        .into_iter()
                        .map(|(k, v)| -> RhaiResult<(String, Value)> {
                            Ok((k.to_string(), from_dynamic(&v)?))
                        })
                        .collect::<RhaiResult<_>>()?;

                    let kwargs = map_to_kwargs(&map);

                    match t.call(kwargs, &tera::State::new(&tera::Context::new())) {
                        Ok(v) => Ok(to_dynamic(v)?),
                        Err(e) => Err(e.to_string().into()),
                    }
                });

                let t = i18n.clone();
                engine.register_fn("t", move |key: &str, lang: &str| -> RhaiResult<Dynamic> {
                    let mut map = HashMap::new();

                    map.insert("key".to_string(), key.into());
                    map.insert("lang".to_string(), lang.into());

                    let kwargs = map_to_kwargs(&map);

                    match t.call(kwargs, &TeraState::new(&TeraContext::new())) {
                        Ok(v) => Ok(to_dynamic(v)?),
                        Err(e) => Err(e.to_string().into()),
                    }
                });

                info!(target: ROOT, "i18n function loaded into Rhai engine");
            }

            engine
        });

        let mut scripts = BTreeMap::new();

        for entry in read_dir(path)? {
            let entry = entry?;
            let script = entry.path();

            if script.is_dir() {
                debug!(target: ROOT, dir = ?entry.file_name().to_string_lossy(), "skip dir");
                continue;
            }
            let extension = script.extension().and_then(|ext| ext.to_str());
            let is_rhai = extension == Some(Self::SCRIPTS_EXT);
            let is_grain = cfg!(feature = "grain") && extension == Some(script::GRAIN_EXT);

            if !is_rhai && !is_grain {
                debug!(target: ROOT, file = ?entry.file_name().to_string_lossy(), "skip non-script file");
                continue;
            }

            let stem = script
                .file_stem()
                .expect("script file has a stem")
                .to_owned();

            if is_grain || !scripts.contains_key(&stem) {
                scripts.insert(stem, script);
            }
        }

        for path in scripts.into_values() {
            let file = path
                .file_name()
                .expect("script file has a name")
                .to_string_lossy();

            let shared_script = Arc::new(
                Script::load(engine, &path)
                    .map_err(|err| Error::string(&format!("`{file}`: {err}")))?,
            );

            debug!(target: ROOT, file = ?file, "load script");

            for name in shared_script.filter_names() {
                let fn_name = name.clone();
                let script = shared_script.clone();

                let f = move |value: &TeraValue,
                              kwargs: Kwargs,
                              _state: &TeraState|
                      -> TeraResult<TeraValue> {
                    let vars = kwargs_to_map(&kwargs);

                    trace!(target: ROOT, fn_name, ?value, ?vars, "Rhai: call Tera filter");

                    let mut obj =
                        to_dynamic(&serde_json::to_value(value).map_err(TeraError::message)?)
                            .unwrap();
                    let dict = to_dynamic(&vars).unwrap().cast::<Map>();

                    let scope = &mut Scope::new();

                    dict.iter().for_each(|(k, v)| {
                        scope.push_dynamic(k.clone(), v.clone());
                    });

                    let options = CallFnOptions::new().bind_this_ptr(&mut obj);

                    let result = script
                        .call(engine, options, scope, &fn_name, (dict,))
                        .map_err(TeraError::message)?;

                    let result = tera_from_json(from_dynamic(&result).unwrap())?;

                    trace!(target: ROOT, ?result, fn_name, ?vars, "Rhai: return value from Tera filter");

                    Ok(result)
                };

                tera.register_filter(name.clone(), f);

                info!(target: ROOT, fn_name = name, file = ?file, "register Tera filter");
            }
        }

        Ok(())
    }
}

/// Convert a plain `HashMap<String, serde_json::Value>` into Tera v2 [`Kwargs`].
pub fn map_to_kwargs(map: &HashMap<String, Value>) -> Kwargs {
    let tera_map: TeraMap = map
        .iter()
        .map(|(k, v)| {
            (
                k.clone().into(),
                tera_from_json(v.clone()).unwrap_or_else(|_| ().into()),
            )
        })
        .collect();
    Kwargs::new(tera_map.into())
}

/// Convert `serde_json::Value` into Tera v2 [`Value`](TeraValue).
pub fn tera_from_json(value: Value) -> TeraResult<TeraValue> {
    Ok(match value {
        Value::Null => ().into(),
        Value::Bool(v) => v.into(),
        Value::Number(v) => v
            .as_i64()
            .map(Into::into)
            .or_else(|| v.as_u64().map(Into::into))
            .or_else(|| v.as_f64().map(Into::into))
            .ok_or_else(|| TeraError::message("invalid number"))?,
        Value::String(v) => v.into(),
        Value::Array(v) => v
            .into_iter()
            .map(tera_from_json)
            .collect::<TeraResult<Vec<_>>>()?
            .into(),
        Value::Object(v) => v
            .into_iter()
            .map(|(k, v)| Ok((k.into(), tera_from_json(v)?)))
            .collect::<TeraResult<TeraMap>>()?
            .into(),
    })
}

/// Convert Tera v2 [`Kwargs`] into a plain `HashMap<String, serde_json::Value>`.
pub fn kwargs_to_map(kwargs: &Kwargs) -> HashMap<String, Value> {
    kwargs
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                serde_json::to_value(v).unwrap_or(Value::Null),
            )
        })
        .collect()
}

/// Loco initializer for the Rhai scripting engine with custom setup.
#[derive(Default)]
pub struct ScriptingEngineInitializerWithSetup<F: Fn(&mut Engine) + Send + Sync + 'static> {
    /// Custom setup for the Rhai [`Engine`], if any.
    setup: Option<F>,
}

/// Loco initializer for the Rhai scripting engine.
pub type ScriptingEngineInitializer = ScriptingEngineInitializerWithSetup<fn(&mut Engine)>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptingEngineInitializerConfig {
    /// Directory containing scripts.
    #[serde(default = "ScriptingEngineInitializerConfig::default_scripts_path")]
    pub scripts_path: PathBuf,
    /// Directory containing Tera filters.
    #[serde(default = "ScriptingEngineInitializerConfig::default_filters_path")]
    pub filters_path: PathBuf,
}

impl Default for ScriptingEngineInitializerConfig {
    #[inline(always)]
    fn default() -> Self {
        Self {
            scripts_path: Self::default_scripts_path(),
            filters_path: Self::default_filters_path(),
        }
    }
}

impl ScriptingEngineInitializerConfig {
    /// Default directory containing scripts.
    pub fn default_scripts_path() -> PathBuf {
        SCRIPTS_DIR.into()
    }
    /// Default directory containing Tera filters.
    pub fn default_filters_path() -> PathBuf {
        FILTER_SCRIPTS_DIR.into()
    }
    /// Create a new [`ScriptingEngineInitializerConfig`] instance from the Loco [`AppContext`].
    pub fn from_app_context(ctx: &AppContext) -> Result<Self> {
        let config = ctx
            .config
            .initializers
            .as_ref()
            .and_then(|m| m.get(ScriptingEngineInitializer::NAME))
            .cloned()
            .unwrap_or_default();

        Ok(serde_json::from_value(config)?)
    }
}

impl<F: Fn(&mut Engine) + Send + Sync + 'static> ScriptingEngineInitializerWithSetup<F> {
    /// Initializer name.
    pub const NAME: &'static str = "scripting";

    /// Create a new [`ScriptingEngineInitializerWithSetup`] instance with custom setup for the Rhai [`Engine`].
    #[inline(always)]
    #[must_use]
    pub fn new_with_setup(setup: F) -> Self {
        Self { setup: Some(setup) }
    }
}

#[async_trait]
impl<F: Fn(&mut Engine) + Send + Sync + 'static> Initializer
    for ScriptingEngineInitializerWithSetup<F>
{
    #[inline(always)]
    fn name(&self) -> String {
        Self::NAME.to_string()
    }

    async fn after_routes(&self, router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        let config = ScriptingEngineInitializerConfig::from_app_context(ctx)?;
        let engine = if let Some(ref setup) = self.setup {
            RhaiScript::new_with_setup(config.scripts_path.clone(), setup)?
        } else {
            RhaiScript::new(config.scripts_path.clone())?
        };

        Ok(router.layer(Extension(ScriptingEngine::from(engine))))
    }
}
