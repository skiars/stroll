fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next(), args.next()) {
        (None, None, None) => stroll::remote::serve(),
        (Some("--agent"), Some(options), None) => stroll::remote::serve_agent(&options),
        (Some("--lsp"), Some(options), None) => stroll::remote::serve_lsp(&options),
        (Some("--lsp-setup"), Some(options), None) => stroll::remote::serve_lsp_setup(&options),
        _ => anyhow::bail!("Invalid remote helper arguments"),
    }
}
