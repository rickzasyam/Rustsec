use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use rustsec_protocol::signaling::{ClientToSignal, SignalToClient};
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

pub struct SignalingClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl SignalingClient {
    pub async fn connect(url: &str) -> Result<Self> {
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
