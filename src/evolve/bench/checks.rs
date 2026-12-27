use super::*;
use crate::sandbox;
use std::ffi::OsString;
fn execute(
    c: &Config,
    cwd: &Path,
    argv: &[OsString],
    secs: u64,
    stop: &Stop,
) -> Result<process::Output> {
    let (mut cmd, _) = sandbox::prepare(c, None, cwd, &[cwd], argv, true)?;
    cmd.env("TMPDIR", cwd).env("TEMP", cwd).env("TMP", cwd);
    process::capture(&mut cmd, None, Duration::from_secs(secs), stop, 8000)
}
fn check_json(result: &Json, expected: &Json) -> bool {
    match (result, expected) {
        (Json::Number(a), Json::Number(b)) => {
            a == b
                || a.as_f64()
                    .zip(b.as_f64())
                    .is_some_and(|(a, b)| (a - b).abs() < 0.00001)
        }
        (Json::Array(a), Json::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| check_json(a, b))
        }
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len()
                && b.iter()
                    .all(|(k, v)| a.get(k).is_some_and(|actual| check_json(actual, v)))
        }
        _ => result == expected,
    }
}
fn check(
    task: &Task,
    spec: &Json,
    root: &Path,
    cfg: &Config,
    stop: &Stop,
) -> Result<process::Output> {
    if let Some(line) = spec.as_str() {
        let cmd = process::shell(line);
        let argv = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(OsString::from)
            .collect::<Vec<_>>();
        return execute(cfg, root, &argv, 300, stop);
    }
    let test = spec["rust_test"].as_str();
    let file = test
        .or_else(|| spec["rust_program"].as_str())
        .context("expected rust_test, rust_program or shell command")?;
    ensure!(
        component(file) && file.ends_with(".rs"),
        "invalid Rust check source"
    );
    let source = if test.is_some() {
        format!(".artel_eval/{file}")
    } else {
        file.to_owned()
    };
    ensure!(beneath(root, &source)?.is_file(), "missing {file}");
    let exe = format!("checker-{}{}", uid(), std::env::consts::EXE_SUFFIX);
    let mut argv: Vec<OsString> = [
        "rustc",
        "--edition=2024",
        "-O",
        "--crate-name",
        "exercise",
        &source,
        "-o",
        &exe,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    if test.is_some() {
        argv.push("--test".into())
    }
    let build = execute(cfg, root, &argv, 180, stop)?;
    if !build.success() {
        return Ok(build);
    }
    let data = spec["output"].as_str();
    let expected = if let Some(path) = data {
        let target = beneath(root, path)?;
        if target.is_file() {
            fs::remove_file(target)?
        }
        let file = spec["expected"].as_str().context("missing expected JSON")?;
        Some(read_json(&beneath(&task.dir.join("hidden"), file)?)?)
    } else {
        None
    };
    let mut args = vec![root.join(exe).into_os_string()];
    if test.is_some() {
        args.push("--test-threads=1".into());
    }
    let out = execute(
        cfg,
        root,
        &args,
        spec["timeout_s"].as_u64().unwrap_or(120).clamp(1, 300),
        stop,
    )?;
    if out.success() {
        if let Some(path) = data {
            let actual = serde_json::from_slice(&read_limited(&beneath(root, path)?, 2_000_000)?)?;
            ensure!(
                check_json(&actual, &expected.unwrap()),
                "incorrect output in {path}"
            )
        }
        if test.is_some() {
            ensure!(
                out.stdout.contains("test result: ok.")
                    && !out.stdout.contains("test result: ok. 0 passed"),
                "Rust checker did not finish any tests"
            );
        }
    }
    Ok(out)
}
pub(super) fn validate(task: &Task, work: &Path, cfg: &Config, stop: &Stop) -> Result<Vec<Json>> {
    let mut results = vec![];
    // Hidden commands are trusted, generated files are not. Never run the
    // compiler with API credentials, additional writable mounts or networking.
    let config = cfg.override_with(
        json!({"agent_env":{"pass":[]},"sandbox":{"writable":[],"temp":false,"network":false}}),
    );
    for (n, spec) in array(&task.spec["hidden"]).iter().enumerate() {
        stop.check()?;
        let stage = tempfile::tempdir()?;
        let root = stage.path().canonicalize()?;
        let run = || -> Result<process::Output> {
            copy_tree(work, &root)?;
            let hidden = task.dir.join("hidden");
            ensure!(
                !root.join(".artel_eval").try_exists()?,
                "reserved check path is occupied"
            );
            if hidden.is_dir() {
                copy_tree(&hidden, &root.join(".artel_eval"))?;
            }
            check(task, spec, &root, &config, stop)
        };
        let (code, detail) = match run() {
            Ok(out) => (
                out.code,
                if out.success() {
                    String::new()
                } else {
                    redact(tail(&out.text(), 1500))
                },
            ),
            Err(e) => (-1, redact(clip(&format!("{e:#}"), 1500))),
        };
        stop.check()?;
        results.push(json!({"index":n+1,"exit":code,"output":detail}));
    }
    Ok(results)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_formatting_is_ignored_but_missing_keys_and_wrong_orders_fail() {
        assert!(check_json(&json!({"n":1}), &json!({"n":1.0})));
        assert!(!check_json(&json!([1, 2]), &json!([2, 1])));
        assert!(!check_json(&json!({"x":1}), &json!({"n":1})));
    }
}
