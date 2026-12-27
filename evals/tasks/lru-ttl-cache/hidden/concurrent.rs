#[path = "../ttlcache.rs"]
mod ttlcache;
use std::sync::Arc;
#[test]
fn concurrent() {
    let cache = Arc::new(ttlcache::TtlCache::new(100, 1000, Arc::new(|| 10)));
    std::thread::scope(|scope| {
        for i in 0..8 {
            let c = cache.clone();
            scope.spawn(move || {
                for n in 0..2000 {
                    c.set(&format!("{i}/{}", n % 150), n);
                    c.get(&format!("{i}/{}", (n * 7) % 150));
                }
            });
        }
    });
    assert_eq!(cache.len(), 100);
}
