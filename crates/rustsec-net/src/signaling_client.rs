use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use rustsec_protocol::signaling::{ClientToSignal, SignalToClient};
use std::sync::Once;
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

static CRYPTO_INIT: Once = Once::new();

#[allow(deprecated)]
fn ensure_rustls_provider() {
    CRYPTO_INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub struct SignalingClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl SignalingClient {
    /// Connects to either `ws://` or TLS-encrypted `wss://` (e.g., Cloudflare Tunnel / Fly.io / HTTPS VPS).
    pub async fn connect(url: &str) -> Result<Self> {
        ensure_rustls_provider();
        let (ws, _resp) = connect_async(url).await?;
        Ok(Self { ws })
    }

    pub async fn send(&mut self, msg: &ClientToSignal) -> Result<()> {
        let text = serde_json::to_string(msg)?;
        self.ws.send(Message::Text(text.into())).await?;
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<SignalToClient> {
        while let Some(frame) = self.ws.next().await {
            let msg = frame?;
            if let Message::Text(txt) = msg {
                let parsed: SignalToClient = serde_json::from_str(&txt)?;
                return Ok(parsed);
            }
        }
        Err(anyhow!("signaling websocket closed"))
    }
}
