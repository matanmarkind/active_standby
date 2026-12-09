/// Generates a collection's `sync` and `unsync` modules, each with the same
/// `$item`s. Write guard methods only call `update_tables*`, which both
/// flavors' guards have, so each is written once for both.
macro_rules! generate_collection {
    (<$($G:ident),*> $Table:ty; $($item:item)*) => {
        pub mod sync {
            use super::*;
            crate::generate_sync_aslock!(<$($G),*> $Table);
            $($item)*
        }

        pub mod unsync {
            use super::*;
            crate::generate_unsync_aslockhandle!(<$($G),*> $Table);
            $($item)*
        }
    };
}

pub mod btreemap;
pub mod btreeset;
pub mod hashmap;
pub mod hashset;
pub mod vec;
