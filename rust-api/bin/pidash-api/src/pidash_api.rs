#![forbid(unsafe_code)]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    opendash_api_bin::run()
}
