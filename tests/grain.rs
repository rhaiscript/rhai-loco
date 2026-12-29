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
fn scripts_filters_and_native_grain_callbacks() {
    let scripts = TestDir::new();
    scripts.write("plain.rhai", "fn run() { this.count += 1; this.count }");
    scripts.write("cached.rhai", "fn run() { 7 }");
    scripts.write("scoped-source.rhai", "fn run(value) { value + input }");
    scripts.write("top-level-source.rhai", "input * 2");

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
        scripts.write(
            "scoped-grain.rgrn",
            compile_grain("fn run(value) { value + input }"),
        );
        scripts.write(
            "scoped-callback.rgrn",
            compile_grain("fn run() { [input].some(|value| value == input) }"),
        );
        scripts.write(
            "top-level-grain.rgrn",
            compile_grain("let values = [input]; values.some(|value| value == input)"),
        );
        scripts.write(
            "callbacks.rgrn",
            compile_grain(
                r#"
                    fn map.map_values(vars) {
                        this.calls += 1;
                        let factor = this.factor;
                        vars.values.map(|value| value * factor)
                    }
                    fn map.map_with_index(vars) {
                        this.calls += 1;
                        vars.values.map(|value, index| value + index)
                    }
                    fn map.map_with_bound_this(vars) {
                        this.calls += 1;
                        let factor = this.factor;
                        vars.values.map(|| this * factor)
                    }
                    fn map.filter_values(vars) {
                        this.calls += 1;
                        let threshold = vars.threshold;
                        vars.values.filter(|value| value > threshold)
                    }
                    fn map.find_value(vars) {
                        this.calls += 1;
                        let threshold = vars.threshold;
                        vars.values.find(|value| value > threshold)
                    }
                    fn map.find_mapped(vars) {
                        this.calls += 1;
                        let factor = this.factor;
                        vars.values.find_map(|value| value * factor)
                    }
                    fn map.any_value(vars) {
                        this.calls += 1;
                        let target = vars.target;
                        vars.values.some(|value| value == target)
                    }
                    fn map.all_positive(vars) {
                        this.calls += 1;
                        vars.values.all(|value| value > 0)
                    }
                    fn map.sum_reduce(vars) {
                        this.calls += 1;
                        vars.values.reduce(|total, value| value + (total ?? 0))
                    }
                    fn map.for_each_values(vars) {
                        this.calls += 1;
                        let factor = this.factor;
                        vars.values.for_each(|value| value + factor);
                        vars.values.len()
                    }
                "#,
            ),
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
    let mut scope = Scope::new();
    scope.push("input", 40_i64);
    assert_eq!(
        script
            .run_script_with_scope("scoped-source", &mut scope, &mut data, "run", (2_i64,))
            .unwrap(),
        42,
        "source functions can read caller-provided scope values"
    );
    assert_eq!(
        script
            .run_script_raw::<i64>("scoped-source", &mut scope, None, "run", (2_i64,),)
            .unwrap(),
        42,
        "raw script calls preserve the Rhai result type without a this pointer"
    );
    assert_eq!(
        script
            .run_script_raw::<i64>(
                scripts.path().join("top-level-source.rhai"),
                &mut scope,
                None,
                "",
                (),
            )
            .unwrap(),
        80,
        "an empty function name evaluates a source file with the supplied scope"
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
                .run_script_with_scope("scoped-grain", &mut scope, &mut data, "run", (2_i64,))
                .unwrap(),
            42,
            "Grain functions can read caller-provided scope values"
        );
        assert!(
            script
                .run_script_raw::<bool>("scoped-callback", &mut scope, None, "run", ())
                .unwrap(),
            "raw Grain calls install lazy callbacks without a this pointer"
        );
        assert!(
            script
                .run_script_raw::<bool>(
                    scripts.path().join("top-level-grain.rgrn"),
                    &mut scope,
                    None,
                    "",
                    ()
                )
                .unwrap(),
            "an empty function name evaluates Grain with lazy callbacks and the supplied scope"
        );
        assert!(matches!(
            *script
                .run_script_raw::<i64>("top-level-grain", &mut scope, None, "", ())
                .unwrap_err(),
            EvalAltResult::ErrorMismatchOutputType(_, _, _)
        ));
        let mut data = serde_json::json!({"factor": 2, "calls": 0});
        let vars = serde_json::json!({
            "values": [1, 2, 3],
            "threshold": 1,
            "target": 3
        });
        let vars = to_dynamic(&vars).unwrap();
        for (function, expected) in [
            ("map_values", serde_json::json!([2, 4, 6])),
            ("map_with_index", serde_json::json!([1, 3, 5])),
            ("map_with_bound_this", serde_json::json!([2, 4, 6])),
            ("filter_values", serde_json::json!([2, 3])),
            ("find_value", serde_json::json!(2)),
            ("find_mapped", serde_json::json!(2)),
            ("any_value", serde_json::json!(true)),
            ("all_positive", serde_json::json!(true)),
            ("sum_reduce", serde_json::json!(6)),
            ("for_each_values", serde_json::json!(3)),
        ] {
            assert_eq!(
                script
                    .run_script("callbacks", &mut data, function, (vars.clone(),))
                    .unwrap(),
                expected,
                "{function}"
            );
        }
        assert_eq!(data["calls"], 10);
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

#[cfg(feature = "grain")]
#[test]
fn grain_tera_filters_support_captured_native_callbacks() {
    let filters = TestDir::new();
    filters.write(
        "selected.rgrn",
        compile_grain(
            r#"
                fn selected(vars) {
                    let value = this;
                    let prefix = vars.prefix;
                    vars.items.some(|x| x == value && x.starts_with(prefix))
                }
            "#,
        ),
    );

    let mut tera = Tera::new();
    RhaiScript::register_tera_filters(
        &mut tera,
        filters.path(),
        |_| {},
        None::<fn(Kwargs, &TeraState) -> TeraResult<TeraValue>>,
    )
    .unwrap();
    tera.add_raw_template(
        "test",
        r#"{{ "ABC123" | selected(items=["missing", "ABC123"], prefix="ABC") }}-{{ "XYZ" | selected(items=["ABC123", "XYZ"], prefix="ABC") }}"#,
    )
    .unwrap();

    assert_eq!(
        tera.render("test", &TeraContext::new()).unwrap(),
        "true-false"
    );
}
