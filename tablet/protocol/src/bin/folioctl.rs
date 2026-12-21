fn main() -> anyhow::Result<()> {
    let text = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("usage: folioctl <command or JSON>"))?;
    let cmd = if text.starts_with('{') {
        text
    } else {
        format!("{text:?}")
    };
    folio_protocol::send(&folio_protocol::decode(cmd.as_bytes())?)
}
