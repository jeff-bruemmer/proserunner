//! Panics while reading a document, caught so that one document can't end
//! a run. `scan` reads every document through `catch`, and reports one that
//! panics as not read. A scanner that can fall back, as MDX does to
//! Markdown, calls its parser through `catch` too.
//!
//! The panic hook runs before a panic unwinds, and the default one prints
//! it. [`quiet_hook`] keeps it quiet for the panics `catch` catches; the
//! binary and the fuzz targets install it.

use std::any::Any;
use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};

thread_local! {
    /// Whether this thread is inside [`catch`].
    static CATCHING: Cell<bool> = const { Cell::new(false) };
}

/// What `f` returns, or why there's nothing when it panics. Only for calls
/// that change nothing outside them, which a panic could leave half
/// changed.
pub(crate) fn catch<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    let outer = CATCHING.replace(true);
    let result = panic::catch_unwind(AssertUnwindSafe(f));
    CATCHING.set(outer);
    result.map_err(|payload| format!("its parser failed ({})", message(&*payload)))
}

/// What a panic said.
fn message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into())
}

/// Wraps the panic hook so that it passes over the panics `catch`
/// catches and handles every other one as before. Where panics abort,
/// nothing is caught, so the hook passes over none.
pub fn quiet_hook() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if cfg!(panic = "abort") || !CATCHING.get() {
            previous(info);
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_says_what_failed() {
        assert_eq!(catch(|| 1), Ok(1));
        let n = 2;
        assert_eq!(
            catch::<()>(|| panic!("plain")),
            Err("its parser failed (plain)".into())
        );
        assert_eq!(
            catch::<()>(|| panic!("made {n}")),
            Err("its parser failed (made 2)".into())
        );
    }
}
