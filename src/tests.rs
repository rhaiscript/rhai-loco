use crate::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rhai-loco-test-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        fs::write(self.0.join(name), data).unwrap();
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[cfg(feature = "grain")]
fn grain(source: &str) -> Vec<u8> {
    let ast = Engine::new().compile(source).unwrap();
    rhai::grain::Compiler::new().compile(&ast).write().unwrap()
}

#[test]
fn source_loading_and_disabled_grain() {
    let dir = TestDir::new();
    let engine = Engine::new();
    dir.write("source.rgrn", "#!/usr/bin/env rhai\nfn value() { 42 }");
    let script = script::Script::load(&engine, &dir.path().join("source.rgrn")).unwrap();
    assert_eq!(
        script
            .call(
                &engine,
                CallFnOptions::new(),
                &mut Scope::new(),
                "value",
                ()
            )
            .unwrap()
            .as_int()
            .unwrap(),
        42
    );
    dir.write("broken.rhai", b"RGRN");
    let err = script::Script::load(&engine, &dir.path().join("broken.rhai"))
        .unwrap_err()
        .to_string();
    #[cfg(feature = "grain")]
    assert!(err.contains("cannot load Rhai Grain"));
    #[cfg(not(feature = "grain"))]
    assert!(err.contains("support is disabled"));
    dir.write("invalid.rhai", [0xff]);
    assert!(script::Script::load(&engine, &dir.path().join("invalid.rhai")).is_err());
}

#[cfg(feature = "grain")]
#[test]
fn file_module_resolver_imports() {
    let dir = TestDir::new();
    let mut engine = Engine::new();
    let mut resolver = FileModuleResolver::new_with_path(dir.path());
    resolver.enable_cache(false);
    engine.set_module_resolver(resolver);
    dir.write("source.rhai", "fn value() { 11 }");
    dir.write("binary.rgrn", grain("fn value() { 22 }"));
    dir.write("both.rhai", "fn value() { 44 }");
    dir.write("both.rgrn", grain("fn value() { 55 }"));
    for (name, expected) in [("source", 11), ("binary", 22), ("both", 55)] {
        let source = format!("import \"{name}\" as m; m::value()");
        assert_eq!(engine.eval::<INT>(&source).unwrap(), expected, "{name}");
        let bytes = grain(&source);
        let program = rhai::grain::Program::read(&bytes).unwrap();
        assert_eq!(
            rhai::grain::Vm::new(&engine)
                .eval(&program)
                .unwrap()
                .as_int()
                .unwrap(),
            expected,
            "{name}"
        );
    }
    dir.write("broken.rgrn", b"RGRN");
    let err = engine
        .eval::<INT>("import \"broken\" as m; m::value()")
        .unwrap_err()
        .to_string();
    assert!(err.contains("Rhai Grain"), "{err}");
}

#[test]
fn request_scripts_and_filters() {
    let dir = TestDir::new();
    dir.write("plain.rhai", "fn run() { this.count += 1; this.count }");
    dir.write("choice.rhai", "fn run() { 1 }");
    dir.write("error.rhai", "fn run() { throw \"failure\"; }");
    dir.write("invalid.rhai", b"RGRN");
    dir.write("module.rhai", "fn value() { 21 }");
    dir.write(
        "imports.rhai",
        "fn run() { import \"module\" as m; m::value() }",
    );
    #[cfg(feature = "grain")]
    {
        dir.write(
            "binary.rhai",
            grain("fn run() { this.count += 2; this.count }"),
        );
        dir.write("fallback.rgrn", grain("fn run() { 9 }"));
        dir.write("choice.rgrn", grain("fn run() { 2 }"));
        dir.write("source.rgrn", "fn run() { 17 }");
        dir.write("preferred.rgrn", b"RGRN");
        dir.write("preferred.rhai", "fn run() { 99 }");
        dir.write(
            "grain-error.rgrn",
            grain("fn run() { throw \"grain failure\"; }"),
        );
        dir.write("module.rgrn", grain("fn value() { 22 }"));
        dir.write(
            "imports.rgrn",
            grain("fn run() { import \"module\" as m; m::value() }"),
        );
    }
    let script = RhaiScript::new_with_setup(dir.path(), |engine| {
        engine.set_module_resolver(FileModuleResolver::new_with_path(dir.path()));
    })
    .unwrap();
    let mut data = serde_json::json!({"count": 0});
    assert_eq!(script.run_script("plain", &mut data, "run", ()).unwrap(), 1);
    assert_eq!(data["count"], 1);
    #[cfg(feature = "grain")]
    assert_eq!(
        script.run_script("choice", &mut data, "run", ()).unwrap(),
        2
    );
    #[cfg(not(feature = "grain"))]
    assert_eq!(
        script.run_script("choice", &mut data, "run", ()).unwrap(),
        1
    );
    assert_eq!(
        script
            .run_script("choice.rhai", &mut data, "run", ())
            .unwrap(),
        1
    );
    #[cfg(feature = "grain")]
    assert_eq!(
        script.run_script("imports", &mut data, "run", ()).unwrap(),
        22
    );
    #[cfg(not(feature = "grain"))]
    assert_eq!(
        script.run_script("imports", &mut data, "run", ()).unwrap(),
        21
    );
    #[cfg(feature = "grain")]
    assert_eq!(
        script
            .run_script("imports.rhai", &mut data, "run", ())
            .unwrap(),
        22
    );
    #[cfg(feature = "grain")]
    {
        assert_eq!(
            script.run_script("binary", &mut data, "run", ()).unwrap(),
            3
        );
        assert_eq!(data["count"], 3);
        assert_eq!(
            script.run_script("fallback", &mut data, "run", ()).unwrap(),
            9
        );
        assert_eq!(
            script.run_script("source", &mut data, "run", ()).unwrap(),
            17
        );
        assert!(script
            .run_script("preferred", &mut data, "run", ())
            .unwrap_err()
            .to_string()
            .contains("Rhai Grain"));
        assert!(script
            .run_script("grain-error", &mut data, "run", ())
            .unwrap_err()
            .to_string()
            .contains("grain failure"));
        dir.write("binary.rhai", b"RGRN");
        assert_eq!(
            script.run_script("binary", &mut data, "run", ()).unwrap(),
            5
        );
    }
    assert_eq!(
        script
            .run_script_if_exists("missing", &mut data, "run", ())
            .unwrap(),
        Value::Null
    );
    assert!(script
        .run_script("error", &mut data, "run", ())
        .unwrap_err()
        .to_string()
        .contains("failure"));
    assert!(script
        .run_script_if_exists("invalid", &mut data, "run", ())
        .is_err());

    let filters = TestDir::new();
    filters.write("filter.rhai", "fn selected(vars) { `source-${this}` }");
    #[cfg(feature = "grain")]
    filters.write("filter.rgrn", grain("fn selected(vars) { `grain-${this}-${vars.n}` } private fn hidden(x) { x } fn wrong(a, b) { a }"));
    #[cfg(feature = "grain")]
    {
        filters.write("binary.rhai", grain("fn binary_filter(vars) { 42 }"));
        filters.write("source.rgrn", "fn source_filter(vars) { 43 }");
    }
    let mut tera = Tera::new();
    filters.write(
        "translated.rhai",
        "fn translated(vars) { t(\"key\", \"en\") }",
    );
    RhaiScript::register_tera_filters(
        &mut tera,
        filters.path(),
        |_| {},
        Some(
            |_kwargs: Kwargs, _state: &TeraState| -> TeraResult<TeraValue> {
                Ok("translated".into())
            },
        ),
    )
    .unwrap();
    tera.add_raw_template("test", "{{ \"value\" | selected(n=7) }}")
        .unwrap();
    let result = tera.render("test", &TeraContext::new()).unwrap();
    #[cfg(feature = "grain")]
    assert_eq!(result, "grain-value-7");
    #[cfg(not(feature = "grain"))]
    assert_eq!(result, "source-value");
    assert!(tera.add_raw_template("hidden", "{{ 1 | hidden }}").is_err());
    assert!(tera.add_raw_template("wrong", "{{ 1 | wrong }}").is_err());
    tera.add_raw_template("translated", "{{ 1 | translated }}")
        .unwrap();
    assert_eq!(
        tera.render("translated", &TeraContext::new()).unwrap(),
        "translated"
    );
    #[cfg(feature = "grain")]
    {
        tera.add_raw_template("mixed", "{{ 1 | binary_filter }}-{{ 1 | source_filter }}")
            .unwrap();
        assert_eq!(tera.render("mixed", &TeraContext::new()).unwrap(), "42-43");
    }
}
