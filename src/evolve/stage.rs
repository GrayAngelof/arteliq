//! Agent workspace projection. Git credentials, release workflows, evaluation
//! inputs and the code selecting champions stay under controller ownership.
use super::*;
use crate::workspace;
fn allowed(path: &Path) -> bool {
    if path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_none_or(|s| s.starts_with('.') || s == "target" || s == "node_modules")
    }) {
        return false;
    }
    if path.starts_with("src/evolve")
        || path == Path::new("tests/bench.rs")
        || path == Path::new("examples/verify_fixtures.rs")
    {
        return false;
    }
    [
        "src", "data", "ui", "crates", "tests", "examples", "docs", "browser",
    ]
    .iter()
    .any(|root| path.starts_with(root))
        || matches!(
            path.to_str(),
            Some(
                "Cargo.toml"
                    | "Cargo.lock"
                    | "README.md"
                    | "NOTICE"
                    | "LICENSE"
                    | "AGENTS.md"
                    | "build.rs"
            )
        )
}
pub fn project(tree: &Path, work: &Path) -> Result<()> {
    let names = git(tree, &["ls-files", "-z", "--cached"])?;
    for file in names.split('\0').filter(|s| !s.is_empty()) {
        let rel = Path::new(file);
        // The controller's library is readable for compiling targeted tests, but
        // its own code and test/measurement data can never be imported back.
        if !allowed(rel) && !rel.starts_with("src/evolve") {
            continue;
        }
        let src = beneath(tree, rel)?;
        if !src.is_file() {
            continue;
        }
        let dst = beneath(work, rel)?;
        fs::create_dir_all(dst.parent().unwrap())?;
        fs::copy(&src, dst)?;
    }
    Ok(())
}
pub fn changes(tree: &Path, work: &Path) -> Result<Vec<String>> {
    let tracked = git(tree, &["ls-files", "-z", "--cached"])?;
    let mut edits = BTreeMap::new();
    for e in walkdir::WalkDir::new(work)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !matches!(
                    e.file_name().to_str(),
                    Some("target" | "node_modules" | ".git" | ".cc" | ".cargo" | ".spill")
                )
        })
    {
        let e = e?;
        if e.file_type().is_dir() {
            continue;
        }
        let rel = e.path().strip_prefix(work)?;
        ensure!(e.file_type().is_file(), "agent produced a special file");
        let dst = beneath(tree, rel)?;
        if dst.is_file() && workspace::digest(&dst)? == workspace::digest(e.path())? {
            continue;
        }
        if !allowed(rel) {
            ensure!(
                !rel.starts_with("evals")
                    && !rel.starts_with("src/evolve")
                    && !rel.starts_with(".github")
                    && rel != Path::new("tests/bench.rs"),
                "protected measurement or release path changed: {}",
                rel.display()
            );
            continue;
        }
        ensure!(
            e.metadata()?.len() <= 16 * 1024 * 1024,
            "proposed file exceeds 16 MiB"
        );
        if rel.starts_with("tests") && dst.exists() {
            let old = fs::read_to_string(&dst)?;
            ensure!(
                fs::read_to_string(e.path())?.contains(old.trim_end()),
                "existing integration tests must be preserved"
            );
        }
        edits.insert(rel.to_owned(), Some(e.path().to_path_buf()));
    }
    for file in tracked.split('\0').filter(|x| !x.is_empty()) {
        let rel = Path::new(file);
        if (allowed(rel) || rel.starts_with("src/evolve")) && !beneath(work, rel)?.exists() {
            ensure!(
                !rel.starts_with("tests")
                    && !rel.starts_with("src/evolve")
                    && !matches!(file, "Cargo.toml" | "Cargo.lock" | "NOTICE" | "LICENSE"),
                "protected file removed: {file}"
            );
            edits.insert(rel.to_owned(), None);
        }
    }
    ensure!(edits.len() <= 200, "proposed change exceeds 200 files");
    for (path, src) in &edits {
        let dst = beneath(tree, path)?;
        if let Some(src) = src {
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::copy(src, dst)?;
        } else if dst.is_file() {
            fs::remove_file(dst)?;
        }
    }
    Ok(edits
        .keys()
        .map(|s| s.to_string_lossy().replace('\\', "/"))
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controller_excludes_git_and_evaluations_and_rejects_tampering() -> Result<()> {
        let t = tempfile::tempdir()?;
        let s = store::fixture(t.path())?;
        for name in [
            "evals/tasks/key",
            "src/evolve/mod.rs",
            "src/agent.rs",
            "tests/public.rs",
            ".github/workflows/release.yml",
        ] {
            let path = s.repo.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "before")?;
        }
        git(&s.repo, &["add", "--", "."])?;
        git(&s.repo, &["commit", "-m", "fixtures"])?;
        let wt = s.tree(&store::current(&s.repo)?)?;
        let job = t.path().join("work");
        project(&wt.path, &job)?;
        for name in ["evals", ".git", ".github"] {
            assert!(!job.join(name).exists())
        }
        fs::write(job.join("src/agent.rs"), "after")?;
        fs::write(job.join("src/evolve/mod.rs"), "tamper")?;
        assert!(changes(&wt.path, &job).is_err());
        assert_eq!(fs::read_to_string(wt.path.join("src/agent.rs"))?, "before");
        fs::write(job.join("src/evolve/mod.rs"), "before")?;
        fs::write(job.join("tests/public.rs"), "before\nnew test")?;
        assert_eq!(
            changes(&wt.path, &job)?,
            ["src/agent.rs", "tests/public.rs"]
        );
        assert_eq!(fs::read_to_string(s.repo.join("src/agent.rs"))?, "before");
        Ok(())
    }
}
