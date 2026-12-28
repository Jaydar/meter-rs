use anyhow::{Context, Result, bail};

#[derive(Debug, PartialEq)]
pub enum PageEnum {
    Display,
    Mac,
    Route,
    PortProxy,
    About,
}

pub struct Args {
    pub page: Option<PageEnum>,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Args> {
    let mut page = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--page" => {
                let value = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .with_context(|| format!("missing value for {arg}"))?;

                page = Some(match value.as_str() {
                    "display" => PageEnum::Display,
                    "mac" => PageEnum::Mac,
                    "route" => PageEnum::Route,
                    "port" => PageEnum::PortProxy,
                    "about" => PageEnum::About,
                    _ => bail!("invalid page value: {}", value),
                });
            }

            _ => bail!("unknown argument: {}", arg),
        }
    }

    Ok(Args { page })
}
