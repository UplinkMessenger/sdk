//! A `wss://` hub is tried over TLS, whatever else the program is built with: 0.1.0 stopped the program instead.

use tokio::io::AsyncReadExt;
use uplink_core::{Hub, Keys};

#[tokio::test]
async fn a_wss_address_opens_with_a_tls_hello() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut first = [0u8; 1];
        socket.read_exact(&mut first).await.unwrap();
        first[0]
    });
    let connected = Hub::connect(
        &format!("wss://127.0.0.1:{port}/hub"),
        Keys::generate(),
        "t",
    )
    .await;
    assert!(connected.is_err());
    assert_eq!(heard.await.unwrap(), 0x16, "not a TLS handshake");
}
