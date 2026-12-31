fn main() {
    // BYLGJA habla ALSA: fuera de Linux no habría audio.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        println!("cargo::error=AURUM es solo para Linux (AURUM builds on Linux only)");
        return;
    }
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new()
            .with_style("fluent-dark".to_string()),
    )
    .unwrap();
}
