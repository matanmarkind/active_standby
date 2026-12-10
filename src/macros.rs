// Useful:
// - https://doc.rust-lang.org/reference/macros-by-example.html
// - cargo-expand
// - https://stackoverflow.com/a/61189128/7223291.
// - https://doc.rust-lang.org/stable/rustdoc/documentation-tests.html#documenting-macros
// - doc tests mock another crate utilizing the macro.

// Stable Rust rejects a bound that doesn't hold on a type without type
// parameters (`trivial_bounds` is unstable), so these macros write bounds on
// the table as `for<'a>`: a non-generic table that isn't `Clone` then only
// lacks `new`, rather than failing to compile.

/// Generates an `AsLockHandle` and guards wrapping a specific type, so you can
/// add methods such as `push` to the write guard instead of calling
/// `update_tables`. This is how `unsync::collections` are built, and it's
/// optional, since the generic `AsLockHandle` works with any type.
///
/// A generic table lists its type parameters first, as in
/// `generate_unsync_aslockhandle!(<K, V> HashMap<K, V>)`.
///
/// # Example
///
/// ```
/// mod as_vec {
///     active_standby::generate_unsync_aslockhandle!(<T> Vec<T>);
///
///     // The mutable interface to offer users. Reads come through `Deref`.
///     impl<T: 'static + Clone + Send> AsLockWriteGuard<'_, T> {
///         active_standby::forward_to_tables! {
///             pub fn push(&mut self, value: T);
///         }
///     }
/// }
///
/// let handle = as_vec::AsLockHandle::new(vec![]);
/// handle.write().push(1);
/// assert_eq!(*handle.read(), [1]);
/// ```
#[macro_export]
macro_rules! generate_unsync_aslockhandle {
    (<$($G:ident),* $(,)?> $Table:ty) => {
        $crate::__generate_write_guard!(unsync <$($G),*> $Table);

        // A new struct, rather than the primitive, so that `write` returns the
        // `AsLockWriteGuard` above. Other methods come through `Deref`.
        pub struct AsLockHandle<$($G),*> {
            inner: $crate::unsync::AsLockHandle<$Table>,
        }

        impl<$($G),*> AsLockHandle<$($G),*> {
            pub fn from_identical(t1: $Table, t2: $Table) -> Self {
                AsLockHandle {
                    inner: $crate::unsync::AsLockHandle::from_identical(t1, t2),
                }
            }

            pub fn write(&self) -> AsLockWriteGuard<'_, $($G),*> {
                AsLockWriteGuard {
                    guard: self.inner.write(),
                }
            }
        }

        impl<$($G),*> AsLockHandle<$($G),*>
        where
            for<'a> $Table: Clone,
        {
            pub fn new(t: $Table) -> Self {
                AsLockHandle {
                    inner: $crate::unsync::AsLockHandle::new(t),
                }
            }
        }

        impl<$($G),*> std::ops::Deref for AsLockHandle<$($G),*> {
            type Target = $crate::unsync::AsLockHandle<$Table>;
            fn deref(&self) -> &Self::Target {
                &self.inner
            }
        }

        // `Clone` and `Default` aren't derived, since a derive would require
        // every type parameter to implement them (e.g. `T` for `Vec<T>`),
        // rather than only what the primitive's impl requires.
        impl<$($G),*> Clone for AsLockHandle<$($G),*> {
            fn clone(&self) -> Self {
                AsLockHandle {
                    inner: self.inner.clone(),
                }
            }
        }

        impl<$($G),*> Default for AsLockHandle<$($G),*>
        where
            for<'a> $crate::unsync::AsLockHandle<$Table>: Default,
        {
            fn default() -> Self {
                AsLockHandle {
                    inner: Default::default(),
                }
            }
        }

        impl<$($G),*> std::fmt::Debug for AsLockHandle<$($G),*>
        where
            for<'a> $Table: std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.inner.fmt(f)
            }
        }
    };
    ($Table:ty) => {
        $crate::generate_unsync_aslockhandle!(<> $Table);
    };
}

/// Generates an `AsLock` and guards wrapping a specific type, so you can add
/// methods such as `push` to the write guard instead of calling
/// `update_tables`. This is how `sync::collections` are built, and it's
/// optional, since the generic `AsLock` works with any type.
///
/// A generic table lists its type parameters first, as in
/// `generate_sync_aslock!(<K, V> HashMap<K, V>)`.
///
/// # Example
///
/// ```
/// mod as_vec {
///     active_standby::generate_sync_aslock!(<T> Vec<T>);
///
///     // The mutable interface to offer users. Reads come through `Deref`.
///     impl<T: 'static + Clone + Send> AsLockWriteGuard<'_, T> {
///         active_standby::forward_to_tables! {
///             pub fn push(&mut self, value: T);
///         }
///     }
/// }
///
/// let table = as_vec::AsLock::new(vec![]);
/// table.write().push(1);
/// assert_eq!(*table.read(), [1]);
/// ```
#[macro_export]
macro_rules! generate_sync_aslock {
    (<$($G:ident),* $(,)?> $Table:ty) => {
        $crate::__generate_write_guard!(sync <$($G),*> $Table);

        // A new struct, rather than the primitive, so that `write` returns the
        // `AsLockWriteGuard` above. Other methods come through `Deref`.
        pub struct AsLock<$($G),*> {
            inner: $crate::sync::AsLock<$Table>,
        }

        impl<$($G),*> AsLock<$($G),*> {
            pub fn from_identical(t1: $Table, t2: $Table) -> Self {
                AsLock {
                    inner: $crate::sync::AsLock::from_identical(t1, t2),
                }
            }

            pub fn from_identical_with_shards(t1: $Table, t2: $Table, num_shards: usize) -> Self {
                AsLock {
                    inner: $crate::sync::AsLock::from_identical_with_shards(t1, t2, num_shards),
                }
            }

            pub fn write(&self) -> AsLockWriteGuard<'_, $($G),*> {
                AsLockWriteGuard {
                    guard: self.inner.write(),
                }
            }
        }

        impl<$($G),*> AsLock<$($G),*>
        where
            for<'a> $Table: Clone,
        {
            pub fn new(t: $Table) -> Self {
                AsLock {
                    inner: $crate::sync::AsLock::new(t),
                }
            }

            pub fn with_shards(t: $Table, num_shards: usize) -> Self {
                AsLock {
                    inner: $crate::sync::AsLock::with_shards(t, num_shards),
                }
            }
        }

        impl<$($G),*> std::ops::Deref for AsLock<$($G),*> {
            type Target = $crate::sync::AsLock<$Table>;
            fn deref(&self) -> &Self::Target {
                &self.inner
            }
        }

        // Not derived, since a derive would require every type parameter to be
        // `Default` (e.g. `T` for `Vec<T>`), rather than only what the
        // primitive's impl requires.
        impl<$($G),*> Default for AsLock<$($G),*>
        where
            for<'a> $crate::sync::AsLock<$Table>: Default,
        {
            fn default() -> Self {
                AsLock {
                    inner: Default::default(),
                }
            }
        }

        impl<$($G),*> std::fmt::Debug for AsLock<$($G),*>
        where
            for<'a> $Table: std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.inner.fmt(f)
            }
        }
    };
    ($Table:ty) => {
        $crate::generate_sync_aslock!(<> $Table);
    };
}

/// The `AsLockWriteGuard` of `generate_sync_aslock!` and
/// `generate_unsync_aslockhandle!`, wrapping `$flavor`'s.
#[doc(hidden)]
#[macro_export]
macro_rules! __generate_write_guard {
    ($flavor:ident <$($G:ident),*> $Table:ty) => {
        // A new struct, rather than the primitive, so that the caller can add
        // methods to it.
        pub struct AsLockWriteGuard<'w, $($G),*> {
            guard: $crate::$flavor::AsLockWriteGuard<'w, $Table>,
        }

        impl<$($G),*> AsLockWriteGuard<'_, $($G),*> {
            pub fn update_tables<'a, R>(
                &'a mut self,
                update: impl $crate::UpdateTables<'a, $Table, R> + 'static + Send,
            ) -> R {
                self.guard.update_tables(update)
            }

            pub fn update_tables_closure<R>(
                &mut self,
                update: impl Fn(&mut $Table) -> R + 'static + Send,
            ) -> R {
                self.guard.update_tables_closure(update)
            }

            pub fn update_tables_with<A, R>(
                &mut self,
                args: A,
                update: impl Fn(&mut $Table, A) -> R + 'static + Send,
            ) -> R
            where
                A: Clone + Send + 'static,
            {
                self.guard.update_tables_with(args, update)
            }
        }

        impl<$($G),*> std::ops::Deref for AsLockWriteGuard<'_, $($G),*> {
            type Target = $Table;
            fn deref(&self) -> &$Table {
                &self.guard
            }
        }

        impl<$($G),*> std::fmt::Debug for AsLockWriteGuard<'_, $($G),*>
        where
            for<'a> $Table: std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.guard.fmt(f)
            }
        }
    };
}

/// Defines write guard methods from the table's own: each signature becomes a
/// method that calls the table's method of the same name on both tables, with
/// the arguments cloned for the first and moved into the second (see
/// `update_tables_with`). Use it in an `impl` of a write guard, such as the
/// one `generate_sync_aslock!` or `generate_unsync_aslockhandle!` generates.
///
/// The arguments must be `Clone + Send + 'static`, and a generic one can be
/// written as `impl Trait`. Write any other method by hand, with
/// `update_tables_with`, `update_tables_closure` or `update_tables`.
///
/// # Example
///
/// ```
/// mod scores {
///     #[derive(Clone, Default)]
///     pub struct Scores {
///         pub total: u64,
///         by_player: std::collections::HashMap<String, u64>,
///     }
///
///     impl Scores {
///         pub fn add(&mut self, player: String, points: u64) {
///             self.total += points;
///             *self.by_player.entry(player).or_default() += points;
///         }
///
///         pub fn reset(&mut self) -> u64 {
///             self.by_player.clear();
///             std::mem::take(&mut self.total)
///         }
///     }
///
///     active_standby::generate_sync_aslock!(Scores);
///
///     impl AsLockWriteGuard<'_> {
///         active_standby::forward_to_tables! {
///             pub fn add(&mut self, player: String, points: u64);
///             pub fn reset(&mut self) -> u64;
///         }
///     }
/// }
///
/// let scores = scores::AsLock::default();
/// scores.write().add("ann".to_string(), 3);
/// assert_eq!(scores.read().total, 3);
/// assert_eq!(scores.write().reset(), 3);
/// assert_eq!(scores.read().total, 0);
/// ```
#[macro_export]
macro_rules! forward_to_tables {
    ($(
        $(#[$attr:meta])*
        $vis:vis fn $name:ident(&mut self $(, $arg:ident: $Arg:ty)* $(,)?) $(-> $R:ty)?;
    )*) => {$(
        $(#[$attr])*
        $vis fn $name(&mut self $(, $arg: $Arg)*) $(-> $R)? {
            self.update_tables_with(($($arg,)*), |table, ($($arg,)*)| table.$name($($arg),*))
        }
    )*};
}
