//! The shipped PowerShell scripts must be pure ASCII. Refs A7 (cross-platform).
//!
//! Windows PowerShell 5.1 (the `powershell.exe` every Windows 10/11 box has)
//! reads a script without a byte-order mark in the ANSI code page, not UTF-8.
//! A UTF-8 em dash (bytes E2 80 94) then decodes as three characters, the last
//! being a right curly quote, which PowerShell accepts as a string delimiter:
//! the string closes early and the rest of the script fails to parse.
//! PowerShell 7 defaults to UTF-8, so the breakage only shows on stock Windows.

use std::path::Path;

#[test]
fn powershell_scripts_are_ascii() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut checked = 0;
    for dir in ["demo"] {
        let entries = std::fs::read_dir(root.join(dir)).expect("read script dir");
        for entry in entries {
            let path = entry.expect("dir entry").path();
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ps1"))
            {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read script");
            if let Some(i) = bytes.iter().position(|b| !b.is_ascii()) {
                let line = bytes[..i].iter().filter(|&&b| b == b'\n').count() + 1;
                panic!(
                    "{} line {line} has a non-ASCII character; Windows PowerShell 5.1 \
                     misreads UTF-8 scripts without a BOM, so use plain ASCII",
                    path.display()
                );
            }
            checked += 1;
        }
    }
    assert!(checked > 0, "no .ps1 scripts found to check");
}
