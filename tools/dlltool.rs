//! Stand-in for GNU `dlltool`, used only while building with Rust's `windows-gnu` toolchain.
//!
//! rustc calls `dlltool` to create import libraries. The one bundled with Rust needs a separate
//! assembler that Rust does not ship, so this forwards the request to the bundled LLVM linker,
//! which writes the same kind of library by itself. `RUST_LLD` holds the path to `rust-lld.exe`.
use std::{env, fs, process::{Command, exit}};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let after = |flag: &str| {
        args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
            .unwrap_or_else(|| { eprintln!("dlltool stand-in: missing {flag}"); exit(2) })
    };
    let (def, dll, out) = (after("-d"), after("-D"), after("-l"));
    // rustc's .def file only lists exports; without a LIBRARY line the DLL name would be guessed.
    let text = fs::read_to_string(&def).expect("read .def");
    let def = format!("{out}.named.def");
    fs::write(&def, format!("LIBRARY \"{dll}\"\n{text}")).expect("write .def");
    let lld = env::var("RUST_LLD").unwrap_or_else(|_| { eprintln!("RUST_LLD is not set"); exit(2) });
    let status = Command::new(lld)
        .args(["-flavor", "link", "/lib", "/machine:x64", "/nologo"])
        .arg(format!("/def:{def}"))
        .arg(format!("/out:{out}"))
        .status();
    match status {
        Ok(s) => exit(s.code().unwrap_or(1)),
        Err(e) => { eprintln!("could not run rust-lld: {e}"); exit(1) }
    }
}
