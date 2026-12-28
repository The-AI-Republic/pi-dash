#![forbid(unsafe_code)]

//! The `opendash` command: the same program as `pidash`, under the Open Dash
//! name (design §5 "P2, rev 5").

fn main() -> anyhow::Result<()> {
    pidash::entry::main("opendash")
}
