//! Embeds the icon and version information in the Windows executable.

use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=resources/windows");

    let part = |name: &str| std::env::var(format!("CARGO_PKG_VERSION_{name}"));
    let numbers = format!(
        "VERSION_NUMBERS={},{},{},0",
        part("MAJOR")?,
        part("MINOR")?,
        part("PATCH")?
    );
    let text = format!("VERSION_TEXT=\"{}\"", std::env::var("CARGO_PKG_VERSION")?);

    // Does nothing when the target is not Windows.
    embed_resource::compile(
        "resources/windows/susuharai.rc",
        embed_resource::ParamsMacros([numbers, text]),
    )
    .manifest_required()?;
    Ok(())
}
