use rhai_loco::*;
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
            "rhai-loco-grain-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
        fs::write(self.0.join(name), contents).unwrap();
    }

    fn create_dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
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
fn compile_grain(source: &str) -> Vec<u8> {
    let ast = Engine::new().compile(source).unwrap();
    grain::Compiler::new()
        .compile(&ast)
        .write()
        .expect("fixture must be serializable")
}

#[test]
fn public_script_and_filter_loading() {
    let scripts = TestDir::new();
    scripts.write("plain.rhai", "fn run() { this.count += 1; this.count }");
    scripts.write("cached.rhai", "fn run() { 7 }");

    #[cfg(feature = "grain")]
    {
        scripts.write(
            "content.rhai",
            compile_grain("fn run() { this.count += 2; this.count }"),
        );
        scripts.write("preferred.rhai", "fn run() { 10 }");
        scripts.write("preferred.rgrn", compile_grain("fn run() { 20 }"));
        scripts.write("source.rgrn", "fn run() { 30 }");
        scripts.write(
            "globals.rgrn",
            compile_grain("let base = 40; fn run() { base + 2 }"),
        );
    }

    let script = RhaiScript::new(scripts.path()).unwrap();
    let mut data = serde_json::json!({"count": 0});
    assert_eq!(script.run_script("plain", &mut data, "run", ()).unwrap(), 1);
    assert_eq!(data["count"], 1);
    assert_eq!(
        script.run_script("cached", &mut data, "run", ()).unwrap(),
        7
    );
    scripts.write("cached.rhai", "fn run() { 8 }");
    assert_eq!(
        script.run_script("cached", &mut data, "run", ()).unwrap(),
        7,
        "compiled scripts remain cached after the source file changes"
    );

    #[cfg(feature = "grain")]
    {
        assert_eq!(
            script.run_script("content", &mut data, "run", ()).unwrap(),
            3
        );
        assert_eq!(
            script
                .run_script("preferred", &mut data, "run", ())
                .unwrap(),
            20
        );
        assert_eq!(
            script.run_script("source", &mut data, "run", ()).unwrap(),
            30
        );
        assert_eq!(
            script.run_script("globals", &mut data, "run", ()).unwrap(),
            42,
            "Grain evaluates top-level statements before calling a function"
        );
        assert_eq!(
            script
                .run_script_if_exists("preferred", &mut data, "run", ())
                .unwrap(),
            20,
            "optional lookup finds a Grain file when no Rhai file has that stem"
        );
    }

    #[cfg(not(feature = "grain"))]
    {
        scripts.write("grain.rhai", b"RGRN");
        assert!(script
            .run_script("grain", &mut data, "run", ())
            .unwrap_err()
            .to_string()
            .contains("support is disabled"));
    }

    let filters = TestDir::new();
    filters.write("selected.rhai", "fn selected(vars) { `source-${this}` }");
    filters.write("ignored.txt", "not valid Rhai source");
    let nested = filters.create_dir("nested");
    fs::write(
        nested.join("nested.rhai"),
        "fn nested_only(vars) { \"unexpected\" }",
    )
    .unwrap();
    #[cfg(feature = "grain")]
    filters.write(
        "selected.rgrn",
        compile_grain("fn selected(vars) { `grain-${this}-${vars.suffix}` }"),
    );

    let mut tera = Tera::new();
    RhaiScript::register_tera_filters(
        &mut tera,
        filters.path(),
        |_| {},
        None::<fn(Kwargs, &TeraState) -> TeraResult<TeraValue>>,
    )
    .unwrap();
    #[cfg(feature = "grain")]
    let expected = "grain-value-ok";
    #[cfg(not(feature = "grain"))]
    let expected = "source-value";
    tera.add_raw_template("test", "{{ \"value\" | selected(suffix=\"ok\") }}")
        .unwrap();
    assert_eq!(tera.render("test", &TeraContext::new()).unwrap(), expected);
    assert!(tera
        .add_raw_template("nested", "{{ 1 | nested_only }}")
        .is_err());
}
