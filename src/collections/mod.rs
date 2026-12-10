pub mod btreemap;
pub mod btreeset;
pub mod hashmap;
pub mod hashset;
pub mod vec;

// The collections have no unsafe code of their own, so their tests skip Miri.
#[cfg(all(test, not(miri)))]
mod model;
