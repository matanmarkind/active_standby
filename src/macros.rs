// Useful:
// - https://doc.rust-lang.org/reference/macros-by-example.html
// - cargo-expand
// - https://stackoverflow.com/a/61189128/7223291.
// - https://doc.rust-lang.org/stable/rustdoc/documentation-tests.html#documenting-macros
// - doc tests mock another crate utilizing the macro.

/// Generates an `AsLockHandle` and guards wrapping a specific type, so you can
/// add methods such as `push` to the write guard instead of calling
/// `update_tables`. This is how `unsync::collections` are built, and it's
/// optional, since the generic `AsLockHandle` works with any type.
///
/// This macro is valid for templated types. The macro can't handle paths, so
/// you can't pass '`std::collections::HashMap`'. In such a case just put the
/// `use` statement in the module.
///
// TODO: Is there some way to get all of the mutable methods of Table and
// automatically generate `UpdateTables` wrappers for them?
/// # Example
///
/// ```
/// mod counter {
///     active_standby::generate_unsync_aslockhandle!(i32);
///
///     // The mutable interface to offer users. Reads come through `Deref`.
///     impl<'w> AsLockWriteGuard<'w> {
///         pub fn add_one(&mut self) {
///             self.guard.update_tables_closure(|table| *table += 1);
///         }
///     }
/// }
///
/// let handle = counter::AsLockHandle::new(0);
/// handle.write().add_one();
/// assert_eq!(*handle.read(), 1);
/// ```
#[macro_export]
macro_rules! generate_unsync_aslockhandle {
    ( $Table:ident
        // Table might be a template type.
        $(<
            // Any number of inner types.
            $( $Inner:tt ),*
        >)?
    ) => {
        // AsLockWriteGuard must be a new struct, because clients will implement the
        // update functions for the generated AsLockWriteGuard type. If this was just
        // a type alias, clients would be blocked from creating impl blocks
        // outside of the active_standby crate.
        pub struct AsLockWriteGuard<'w, $($($Inner),*)?> {
            guard: $crate::unsync::AsLockWriteGuard<'w, $Table $(< $($Inner),* >)?>,
        }

        // Allow the user to `update_tables` directly in case there is an interface missing.
        impl<'w, $($($Inner),*)?> AsLockWriteGuard<'w, $($($Inner),*)?> {
            pub fn update_tables<'a, R>(
                &'a mut self,
                update: impl $crate::UpdateTables<'a, $Table$(< $($Inner),* >)?, R> + 'static + Sized + Send,
            ) -> R {
                self.guard.update_tables(update)
            }

            pub fn update_tables_closure<R>(
                &mut self,
                update: impl Fn(&mut $Table$(< $($Inner),* >)?) -> R + 'static + Sized + Send,
            ) -> R {
                self.guard.update_tables_closure(update)
            }
        }

        // Deref should pass through the wrapper AsLockWriteGuard and look like the
        // user holds a primitive AsLockWriteGuard to the underlying table.
        impl<'w, $($($Inner),*)?> std::ops::Deref for AsLockWriteGuard<'w, $($($Inner),*)?> {
            type Target = $Table$(< $($Inner),* >)?;
            fn deref(&self) -> &Self::Target {
                &*self.guard
            }
        }

        // Debug should pass through the wrapper AsLockWriteGuard and look like the
        // user holds a primitive AsLockWriteGuard to the underlying table.
        impl<'w, $($($Inner),*)?> std::fmt::Debug for AsLockWriteGuard<'w, $($($Inner),*)?>
            where $Table$(<$($Inner),*>)? : std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.guard.fmt(f)
            }
        }

        type AsLockHandleAlias$(< $($Inner),* >)? =
            $crate::unsync::AsLockHandle<$Table $(< $($Inner),* >)? >;

        // AsLockHandle needs to be a new struct, because we need to "override"
        // the inner call to 'write' so that it will produce the new AsLockWriteGuard
        // type that is defined here.
        #[derive(Clone)]
        pub struct AsLockHandle$(< $($Inner),* >)? {
            inner: AsLockHandleAlias$(< $($Inner),* >)?,
        }

        impl$(< $($Inner),* >)? AsLockHandle$(< $($Inner),* >)? {
            pub fn from_identical(
                t1: $Table $(< $($Inner),* >)?,
                t2: $Table $(< $($Inner),* >)?
            ) -> AsLockHandle$(<$($Inner),*>)? {
                AsLockHandle {
                    inner: AsLockHandleAlias::from_identical(t1, t2)
                }
            }

            pub fn write(&self) -> AsLockWriteGuard<'_, $($($Inner),*)?> {
                // Type conversion from generic AsLockWriteGuard to the generated AsLockWriteGuard.
                AsLockWriteGuard {
                    guard: self.inner.write()
                }
            }
        }

        impl$(< $($Inner),* >)? AsLockHandle$(< $($Inner),* >)?
        where
            $Table$(<$($Inner),*>)? : Clone,
        {
            pub fn new(t: $Table $(< $($Inner),* >)?) -> AsLockHandle$(<$($Inner),*>)? {
                AsLockHandle {
                    inner: AsLockHandleAlias::from_identical(t.clone(), t)
                }
            }
        }

        impl$(< $($Inner),* >)? std::ops::Deref  for AsLockHandle$(< $($Inner),* >)? {
            type Target = AsLockHandleAlias$(< $($Inner),* >)?;
            fn deref(&self) -> &Self::Target {
                &self.inner
            }
        }

        // Not derived: `#[derive(Default)]` would require every type parameter
        // to be `Default` (e.g. `T` for `Vec<T>`), while this only requires
        // what the primitive's `Default` does: that the underlying table be
        // `Default + Clone`.
        impl$(< $($Inner),* >)? Default for AsLockHandle$(< $($Inner),* >)?
        where
            AsLockHandleAlias$(< $($Inner),* >)?: Default,
        {
            fn default() -> Self {
                AsLockHandle {
                    inner: AsLockHandleAlias::default()
                }
            }
        }

        // Impl locally to make this wrapper transparent.
        impl$(< $($Inner),* >)? std::fmt::Debug  for AsLockHandle$(< $($Inner),* >)?
            where $Table$(<$($Inner),*>)? : std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.inner.fmt(f)
            }
        }
    }
}

/// Renamed to `generate_unsync_aslockhandle` in 3.0.0, along with the
/// `lockless` module (now `unsync`).
#[deprecated(since = "3.0.0", note = "renamed to `generate_unsync_aslockhandle`")]
#[macro_export]
macro_rules! generate_lockless_aslockhandle {
    ($($tokens:tt)*) => {
        $crate::generate_unsync_aslockhandle!($($tokens)*);
    };
}

/// Generates an `AsLock` and guards wrapping a specific type, so you can add
/// methods such as `push` to the write guard instead of calling
/// `update_tables`. This is how `sync::collections` are built, and it's
/// optional, since the generic `AsLock` works with any type.
///
/// This macro is valid for templated types. The macro can't handle paths, so
/// you can't pass '`std::collections::HashMap`'. In such a case just put the
/// `use` statement in the module.
///
/// # Example
///
/// ```
/// mod counter {
///     active_standby::generate_sync_aslock!(i32);
///
///     // The mutable interface to offer users. Reads come through `Deref`.
///     impl<'w> AsLockWriteGuard<'w> {
///         pub fn add_one(&mut self) {
///             self.guard.update_tables_closure(|table| *table += 1);
///         }
///     }
/// }
///
/// let table = counter::AsLock::new(0);
/// table.write().add_one();
/// assert_eq!(*table.read(), 1);
/// ```
#[macro_export]
macro_rules! generate_sync_aslock {
    ( $Table:ident
        // Table might be a template type.
        $(<
            // Any number of inner types.
            $( $Inner:tt ),*
        >)?
    ) => {
        // AsLockWriteGuard must be a new struct, because clients will implement the
        // update functions for the generated AsLockWriteGuard type. If this was just
        // a type alias, clients would be blocked from creating impl blocks
        // outside of the active_standby crate.
        pub struct AsLockWriteGuard<'w, $($($Inner),*)?> {
            guard: $crate::sync::AsLockWriteGuard<'w, $Table $(< $($Inner),* >)?>,
        }

        // Allow the user to `update_tables` directly in case there is an interface missing.
        impl<'w, $($($Inner),*)?> AsLockWriteGuard<'w, $($($Inner),*)?> {
            pub fn update_tables<'a, R>(
                &'a mut self,
                update: impl $crate::UpdateTables<'a, $Table$(< $($Inner),* >)?, R> + 'static + Sized + Send,
            ) -> R {
                self.guard.update_tables(update)
            }

            pub fn update_tables_closure<R>(
                &mut self,
                update: impl Fn(&mut $Table$(< $($Inner),* >)?) -> R + 'static + Sized + Send,
            ) -> R {
                self.guard.update_tables_closure(update)
            }
        }

        // Deref should pass through the wrapper AsLockWriteGuard and look like the
        // user holds a primitive AsLockWriteGuard to the underlying table.
        impl<'w, $($($Inner),*)?> std::ops::Deref for AsLockWriteGuard<'w, $($($Inner),*)?> {
            type Target = $Table$(< $($Inner),* >)?;
            fn deref(&self) -> &Self::Target {
                &*self.guard
            }
        }

        // Debug should pass through the wrapper AsLockWriteGuard and look like the
        // user holds a primitive AsLockWriteGuard to the underlying table.
        impl<'w, $($($Inner),*)?> std::fmt::Debug for AsLockWriteGuard<'w, $($($Inner),*)?>
            where $Table$(<$($Inner),*>)? : std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.guard.fmt(f)
            }
        }

        type AsLockAlias$(< $($Inner),* >)? =
            $crate::sync::AsLock<$Table $(< $($Inner),* >)? >;

        // AsLock needs to be a new struct, because we need to "override" the
        // inner call to 'write' so that it will produce the new AsLockWriteGuard
        // type that is defined here. Note that AsLock is not identical to
        // AsLockHandle. For instance there is no Clone for AsLock, since it is
        // meant to be behind an Arc.
        pub struct AsLock$(< $($Inner),* >)? {
            inner: AsLockAlias$(< $($Inner),* >)?,
        }

        impl$(< $($Inner),* >)? AsLock$(< $($Inner),* >)? {
            pub fn from_identical(
                t1: $Table $(< $($Inner),* >)?,
                t2: $Table $(< $($Inner),* >)?
            ) -> AsLock$(<$($Inner),*>)? {
                AsLock {
                    inner: AsLockAlias::from_identical(t1, t2)
                }
            }

            pub fn from_identical_with_shards(
                t1: $Table $(< $($Inner),* >)?,
                t2: $Table $(< $($Inner),* >)?,
                num_shards: usize,
            ) -> AsLock$(<$($Inner),*>)? {
                AsLock {
                    inner: AsLockAlias::from_identical_with_shards(t1, t2, num_shards)
                }
            }

            pub fn write(&self) -> AsLockWriteGuard<'_, $($($Inner),*)?> {
                AsLockWriteGuard {
                    guard: self.inner.write()
                }
            }
        }

        impl$(< $($Inner),* >)? AsLock$(< $($Inner),* >)?
        where
            $Table$(<$($Inner),*>)? : Clone,
        {
            pub fn new(t: $Table $(< $($Inner),* >)?) -> AsLock$(<$($Inner),*>)? {
                AsLock {
                    inner: AsLockAlias::new(t)
                }
            }

            pub fn with_shards(
                t: $Table $(< $($Inner),* >)?,
                num_shards: usize,
            ) -> AsLock$(<$($Inner),*>)? {
                AsLock {
                    inner: AsLockAlias::with_shards(t, num_shards)
                }
            }
        }

        impl$(< $($Inner),* >)? std::ops::Deref  for AsLock$(< $($Inner),* >)? {
            type Target = AsLockAlias$(< $($Inner),* >)?;
            fn deref(&self) -> &Self::Target {
                &self.inner
            }
        }

        impl$(< $($Inner),* >)? std::fmt::Debug  for AsLock$(< $($Inner),* >)?
            where $Table$(<$($Inner),*>)? : std::fmt::Debug,
        {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.inner.fmt(f)
            }
        }

        // Not derived: `#[derive(Default)]` would require every type parameter
        // to be `Default` (e.g. `T` for `Vec<T>`), while this only requires
        // what the primitive's `Default` does: that the underlying table be
        // `Default + Clone`.
        impl$(< $($Inner),* >)? Default for AsLock$(< $($Inner),* >)?
        where
            AsLockAlias$(< $($Inner),* >)?: Default,
        {
            fn default() -> Self {
                AsLock {
                    inner: AsLockAlias::default()
                }
            }
        }
    }
}
