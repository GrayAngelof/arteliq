#[path = "../tickets.rs"]
mod tickets;
use std::{
    io::Write,
    process::{Command, Output, Stdio},
    sync::OnceLock,
};
use tickets::{create, import_csv};

fn cli(args: &[&str], stdin: &str) -> Output {
    static BUILD: OnceLock<()> = OnceLock::new();
    let bin = format!("./.artel_eval/ticket-cli{}", std::env::consts::EXE_SUFFIX);
    BUILD.get_or_init(|| {
        assert!(
            Command::new("rustc")
                .args(["--edition=2024", "cli.rs", "-o", &bin])
                .status()
                .unwrap()
                .success()
        );
    });
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !stdin.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn order_identity_and_duplicates() {
    let csv = "\nid,title\r\n b , one \r\n\r\nB,two\nb,one\n007,three\n7,four\n";
    let tickets = import_csv(csv).unwrap();
    let pairs = tickets
        .iter()
        .map(|r| (r.id.as_str(), r.title.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        pairs,
        [("b", "one"), ("B", "two"), ("007", "three"), ("7", "four")]
    );
}
#[test]
fn header_only() {
    assert!(import_csv("id,title\n\n").unwrap().is_empty());
}

#[test]
fn bad_rows() {
    for bad in [
        "",
        "title,id\nA,B",
        "id,title\n1",
        "id,title\n1,foo,bar",
        "id,title\n ,valid",
        "id,title\n1, ",
        "id,title\n1,x\n 1 ,y",
        "id,title\n1,\"unterminated",
    ] {
        assert!(import_csv(bad).is_err(), "{bad:?}");
    }
}
#[test]
fn quoted_multiline() {
    let input = "id,title\n42,\"Срочно, \"\"сеть\"\"\nофис\"\n";
    let row = import_csv(input).unwrap();
    assert_eq!(row[0].title, "Срочно, \"сеть\"\nофис");
    let result = cli(&["import"], input);
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim(),
        r#"[{"id":"42","title":"Срочно, \"сеть\"\nофис"}]"#
    );
}
#[test]
fn atomic_failure() {
    for row in ["1,other", "bad", "2, "] {
        let output = cli(&["import"], &format!("id,title\n1,first\n{row}\n"));
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).trim().is_empty());
    }
}
#[test]
fn legacy() {
    let input = "  архив  ";
    let result = cli(&["create", "3", input], "");
    assert_eq!(create(3, input).title, input);
    assert_eq!(create(3, input).id, "3");
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim(),
        r#"{"id":"3","title":"  архив  "}"#
    );
}
