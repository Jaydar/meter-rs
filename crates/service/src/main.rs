#![windows_subsystem = "windows"]

fn main() -> anyhow::Result<()> {
    monix_service::dispatch(None)
}
