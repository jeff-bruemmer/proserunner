0//! Drivel in comments, to check source code with. In order to be read, a
//! comment has to be written.

/// Returns the the sum.
///
/// ```
/// let utilize = 1; // Code in documentation isn't checked.
/// ```
///
/// Read more about it [here](https://example.com).
fn utilize() -> u32 {
    let url = "// FIX THIS isn't a comment";
    // A software
    // program, on two lines.
    url.len() as u32 // quick as lightning
}

// proserunner-disable-next-line default/needless-variants
// We utilize it.
/* We utilize it. */
