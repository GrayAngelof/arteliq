#[test]
fn content() {
    let text = std::fs::read_to_string("adr-001.md")
        .unwrap()
        .to_lowercase();
    for group in [
        &["sqlite"][..],
        &["postgres"],
        &["backup", "бэкап", "резервн"],
        &["migration", "миграц"],
        &["concurren", "конкурент", "параллел", "wal"],
    ] {
        assert!(
            group.iter().any(|word| text.contains(word)),
            "missing topic {group:?}"
        );
    }
    let n = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .count();
    assert!((300..=900).contains(&n), "word count {n}");
}
