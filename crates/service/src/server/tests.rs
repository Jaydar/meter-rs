use super::*;

#[tokio::test]
async fn pipe_lifecycle() -> Result<()> {
    let listener = listener(true)?;
    let pid = std::process::id();
    let exercise = async {
        let mut first = connect(PIPE, pid, FPS).await?;
        let mut bytes = [0; SIZE];
        first.read_exact(&mut bytes).await?;
        assert_eq!(Snapshot::decode(bytes, FPS)?, Snapshot::default());
        let mut second = connect(PIPE, pid, FPS).await?;
        second.read_exact(&mut bytes).await?;
        drop(first);
        tokio::time::sleep(Duration::from_millis(650)).await;
        second.read_exact(&mut bytes).await?;
        drop(second);
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(serve(listener), exercise)
    }).await??;
    Ok(())
}
