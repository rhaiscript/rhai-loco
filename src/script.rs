use crate::{
    CallFnOptions, Dynamic, Engine, EvalAltResult, FnAccess, FuncArgs, Position, RhaiResult, Scope,
    AST,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const GRAIN_MAGIC: &[u8] = b"RGRN";
pub(crate) const GRAIN_EXT: &str = "rgrn";

#[derive(Debug)]
pub(crate) enum Script {
    Ast(AST),
    #[cfg(feature = "grain")]
    Grain(rhai::grain::SharedProgram),
}

impl Script {
    pub(crate) fn load(engine: &Engine, path: &Path) -> RhaiResult<Self> {
        let bytes = fs::read(path).map_err(|err| {
            EvalAltResult::ErrorSystem(
                format!("cannot read script file '{}'", path.display()),
                err.into(),
            )
        })?;

        if bytes.starts_with(GRAIN_MAGIC) {
            #[cfg(feature = "grain")]
            {
                let mut program = rhai::grain::Program::read(&bytes)
                    .map_err(|err| {
                        EvalAltResult::ErrorRuntime(
                            format!("cannot load Rhai Grain file '{}': {err}", path.display())
                                .into(),
                            Position::NONE,
                        )
                    })?
                    .into_owned();
                program.set_source(path.to_string_lossy().as_ref());
                return Ok(Self::Grain(program.into_shared()));
            }
            #[cfg(not(feature = "grain"))]
            return Err(EvalAltResult::ErrorRuntime(
                format!("Rhai Grain support is disabled: '{}'", path.display()).into(),
                Position::NONE,
            )
            .into());
        }

        let mut text = String::from_utf8(bytes).map_err(|err| {
            EvalAltResult::ErrorSystem(
                format!("cannot read script file '{}'", path.display()),
                err.into(),
            )
        })?;
        if text.starts_with("#!") {
            match text.find('\n') {
                Some(n) => {
                    text.drain(..n);
                }
                None => text.clear(),
            }
        }
        let mut ast = engine.compile(&text)?;
        ast.set_source(path.to_string_lossy().as_ref());
        Ok(Self::Ast(ast))
    }

    pub(crate) fn source(&self) -> Option<&str> {
        match self {
            Self::Ast(ast) => ast.source(),
            #[cfg(feature = "grain")]
            Self::Grain(program) => program.source().map(|source| source.as_str()),
        }
    }

    pub(crate) fn filter_names(&self) -> Vec<String> {
        match self {
            Self::Ast(ast) => ast
                .iter_functions()
                .filter(|f| f.access != FnAccess::Private && f.params.len() == 1)
                .map(|f| f.name.to_string())
                .collect(),
            #[cfg(feature = "grain")]
            Self::Grain(program) => program
                .iter_functions()
                .filter(|f| f.access != FnAccess::Private && f.params.len() == 1)
                .map(|f| f.name.to_string())
                .collect(),
        }
    }

    pub(crate) fn call(
        &self,
        engine: &Engine,
        options: CallFnOptions,
        scope: &mut Scope,
        name: &str,
        args: impl FuncArgs,
    ) -> RhaiResult<Dynamic> {
        match self {
            Self::Ast(ast) => engine.call_fn_with_options(options, scope, ast, name, args),
            #[cfg(feature = "grain")]
            Self::Grain(program) => rhai::grain::Vm::new(engine)
                .call_fn_with_options(options, scope, program, name, args),
        }
    }
}

pub(crate) fn select_path(mut path: PathBuf) -> io::Result<PathBuf> {
    if path.extension().is_some() {
        return Ok(path);
    }
    #[cfg(feature = "grain")]
    {
        path.set_extension(GRAIN_EXT);
        match fs::metadata(&path) {
            Ok(_) => return Ok(path),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    path.set_extension("rhai");
    Ok(path)
}
