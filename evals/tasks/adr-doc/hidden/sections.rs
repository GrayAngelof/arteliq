#[test]
fn sections() {
    let text = std::fs::read_to_string("adr-001.md")
        .unwrap()
        .to_lowercase();
    for key in ["context", "decision", "alternatives", "consequences"] {
        assert!(
            text.lines().any(|line| line.starts_with('#')
                && line.trim_start_matches('#').trim_start().starts_with(key)),
            "missing chapter {key}"
        );
    }
}
