#[path = "../ttlcache.rs"]
mod ttlcache;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
#[test]
fn lru_expires_exactly_once() {
    let time = Arc::new(AtomicU64::new(0));
    let t = time.clone();
    let c = ttlcache::TtlCache::new(2, 10, Arc::new(move || t.load(Ordering::SeqCst)));
    c.set("a", 1);
    c.set("b", 2);
    assert_eq!(c.get("a"), Some(1));
    c.set("c", 3);
    assert!(!c.contains("b"));
    assert_eq!(c.get("a"), Some(1));
    assert_eq!(c.get("c"), Some(3));
    assert_eq!(c.stats().evictions, 1);
    time.store(11, Ordering::SeqCst);
    assert_eq!(c.get("a"), None);
    assert_eq!(c.len(), 0);
    let exp = c.stats().expirations;
    assert_eq!(exp, 2);
    assert_eq!(c.get("a"), None);
    assert_eq!(c.stats().expirations, exp);
    c.set("x", 1);
    assert!(c.delete("x"));
    assert!(!c.delete("x"));
    assert!(c.stats().hits >= 3 && c.stats().misses >= 2);
}
