use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use rustsec_protocol::signaling::{ClientToSignal, SignalToClient};
use std::sync::Once;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::{
    connect_async_with_config, tungstenite::Message, MaybeTlsStream, WebSocketStream,
};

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
    /// Connects to either `ws://` or TLS-encrypted `wss://` (e.g., Cloudflare Tunnel / Fly.io / HTTPS VPS)
    /// with TCP_NODELAY enabled for low-latency signaling and optional WSS Binary Relay fallback.
    pub async fn connect(url: &str) -> Result<Self> {
        ensure_rustls_provider();
        let (ws, _resp) = connect_async_with_config(url, None, true).await?;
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

    /// Transitions this live WebSocket into a zero-knowledge binary relay channel pair (`tx`, `rx`).
    /// Used automatically when direct UDP hole-punching is blocked by strict corporate/symmetric NAT.
    pub fn into_binary_relay_channels(self) -> (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) {
        let (mut ws_tx, mut ws_rx) = self.ws.split();
        // Tight 64-shard send queue keeps WSS Relay real-time (<50ms) and propagates backpressure immediately
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(256);

        tokio::spawn(async move {
            while let Some(bytes) = out_rx.recv().await {
                if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                    break;
                }
            }
            let _ = ws_tx.close().await;
        });

        tokio::spawn(async move {
            while let Some(Ok(frame)) = ws_rx.next().await {
                if let Message::Binary(data) = frame {
                    if in_tx.send(data.to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        });

        (out_tx, in_rx)
    }
}
