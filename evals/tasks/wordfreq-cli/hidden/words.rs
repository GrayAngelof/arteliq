#[path = "../wordfreq.rs"]
mod wordfreq;
use wordfreq::top_words;
#[test]
fn unicode_and_ties() {
    assert_eq!(
        top_words("b a B, a! c", 2),
        vec![("a".to_owned(), 2), ("b".to_owned(), 2)]
    );
    assert_eq!(
        top_words("Привет, мир! Мир", 1),
        vec![("мир".to_owned(), 2)]
    );
    assert_eq!(top_words("Oдин,два", 2).len(), 2);
    assert!(top_words("", 3).is_empty());
    assert!(top_words("ok", 0).is_empty());
}
