#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::args()
        .nth(1)
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(18888);
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = cordis_hotplug::App::new(tokio::runtime::Handle::current(), url.clone());
    println!("Cordis hotplug: {url} (pid {})", std::process::id());
    axum::serve(listener, cordis_hotplug::router(app.clone()))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    app.close().await;
    Ok(())
}
