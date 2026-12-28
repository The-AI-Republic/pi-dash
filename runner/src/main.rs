#![forbid(unsafe_code)]

//! The `pidash` command (design §5 "P2, rev 5"). `src/bin/opendash.rs` is the
//! same program under the `opendash` name; both run [`pidash::entry::main`].

fn main() -> anyhow::Result<()> {
    pidash::entry::main("pidash")
}
