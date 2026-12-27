use super::*;

fn git(cwd: &Path, args: &[&str]) -> Result<process::Output> {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env_clear()
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", cwd)
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
        ])
        .args(args);
    for key in ["PATH", "SystemRoot", "TEMP", "TMP", "SSL_CERT_FILE"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    process::run(&mut cmd, if args[0] == "ls-remote" { 30 } else { 120 })
}
fn readme(cache: &Path, id: &str, url: &str) -> Result<Json> {
    let path = local(cache, id, "md")?;
    let meta = local(cache, id, "json")?;
    if path.is_file() && meta.is_file() {
        return read_json(&meta);
    }
    let tmp = tempfile::tempdir()?;
    git(
        tmp.path(),
        &[
            "clone",
            "--quiet",
            "--depth=1",
            "--filter=blob:none",
            "--no-checkout",
            url,
            "repo",
        ],
    )?
    .checked()?;
    let cwd = tmp.path().join("repo");
    let run = |args: &[&str]| -> Result<String> {
        let out = git(&cwd, args)?;
        ensure!(
            out.success() && !out.truncated,
            "Git failed or exceeded the output limit"
        );
        Ok(out.stdout)
    };
    let date = run(&["log", "-1", "--format=%cI"])?;
    let listing = run(&["ls-tree", "--name-only", "HEAD"])?;
    let mut data = json!({"last_commit":date.trim(),"readme_chars":null,"readme":null,
        "top_level":listing.lines().take(80).collect::<Vec<_>>()});
    if let Some(file) = listing.lines().find(|f| {
        matches!(
            f.to_lowercase().as_str(),
            "readme.md" | "readme.mdx" | "readme.rst" | "readme"
        )
    }) {
        let text = run(&["show", &format!("HEAD:{file}")])?;
        atomic(&path, clip(&text, 200_000))?;
        data["readme"] = json!(path.file_name().unwrap().to_string_lossy());
        data["readme_chars"] = json!(text.chars().count());
    }
    write_json(&meta, &data)?;
    Ok(data)
}
fn process_row(row: &mut Json, fetch: Option<(&Path, &[String])>) -> Result<()> {
    let id = string(&row["repo"]);
    if id.starts_with("closed:") {
        if fetch.is_none() {
            row["status"] = json!("closed")
        }
        return Ok(());
    }
    let url = format!("https://github.com/{id}.git");
    if let Some((cache, categories)) = fetch {
        if row["status"] == "alive" && categories.iter().any(|cat| row["category"] == *cat) {
            let meta = readme(cache, id, &url)?;
            for k in ["readme_chars", "last_commit"] {
                row[k] = meta[k].clone()
            }
        }
    } else {
        let tmp = tempfile::tempdir()?;
        let result = git(tmp.path(), &["ls-remote", "--heads", &url])?;
        row["status"] = json!(if result.success() {
            "alive"
        } else if result.timed_out {
            "timeout"
        } else {
            "unavailable"
        });
    }
    Ok(())
}
pub(super) fn run(rows: &mut [Json], jobs: usize, fetch: Option<(&Path, &[String])>) -> Result<()> {
    ensure!((1..=24).contains(&jobs), "use between 1 and 24 workers");
    let chunk = rows.len().div_ceil(jobs).max(1);
    std::thread::scope(|scope| {
        for batch in rows.chunks_mut(chunk) {
            scope.spawn(move || {
                for row in batch {
                    if let Err(e) = process_row(row, fetch) {
                        eprintln!("{}: {}", string(&row["repo"]), e)
                    }
                }
            });
        }
    });
    Ok(())
}
