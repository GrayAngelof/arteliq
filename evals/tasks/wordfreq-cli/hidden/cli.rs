use std::process::Command;
#[test]
fn command() {
    let bin = std::env::current_dir()
        .unwrap()
        .join(format!("words{}", std::env::consts::EXE_SUFFIX));
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "wordfreq.rs", "-o"])
            .arg(&bin)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write("test input.txt", "x y x z x y").unwrap();
    let out = Command::new(bin)
        .args(["test input.txt", "-n", "2"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["x\t3", "y\t2"]
    );
}
