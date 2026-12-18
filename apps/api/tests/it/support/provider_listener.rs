use anyhow::{Result, ensure};
use ironrag_backend::shared::provider_base_url::resolve_runtime_provider_base_url;
use tokio::net::TcpListener;

pub(crate) async fn bind() -> Result<(TcpListener, String)> {
    // Docker redirects private-provider loopback URLs to the host. A UDP
    // connect selects this process's routed interface without sending a packet.
    let route = std::net::UdpSocket::bind("0.0.0.0:0")?;
    route.connect("192.0.2.1:9")?;
    let host = route.local_addr()?.ip();
    ensure!(!host.is_loopback() && !host.is_unspecified(), "fixture needs a routed IP");
    let listener = TcpListener::bind((host, 0)).await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    assert_eq!(
        resolve_runtime_provider_base_url(true, &base_url),
        base_url,
        "provider transport must not redirect the in-process fixture to a Docker host"
    );
    Ok((listener, base_url))
}
