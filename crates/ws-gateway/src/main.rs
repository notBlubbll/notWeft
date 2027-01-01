//! A fixed Weft server behind a binary WebSocket. TCP serves the ticket;
//! the actual game stream is bidirectional QUIC with ALPN weft/1.
use futures_util::{SinkExt, StreamExt};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey, endpoint::presets};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_websockets::{Limits, Message, ServerBuilder};

type Error = Box<dyn std::error::Error + Send + Sync>;
const MAX: usize = 64 << 20;

async fn target(address: &str) -> Result<EndpointAddr, Error> {
    let tcp = TcpStream::connect(address).await?;
    let peer = tcp.peer_addr()?;
    let mut ticket = String::new();
    tcp.take(4096).read_to_string(&mut ticket).await?;
    let id: EndpointId = ticket.trim().split(';').next().unwrap_or("").parse()?;
    Ok(EndpointAddr::new(id).with_ip_addr(peer))
}

async fn serve(stream: TcpStream, upstream: &str, allowed: &[String]) -> Result<(), Error> {
    stream.set_nodelay(true)?;
    let wait = Duration::from_secs(10);
    let (req, mut ws) = timeout(
        wait,
        ServerBuilder::new()
            .limits(Limits::default().max_payload_len(Some(MAX + 4)))
            .accept(stream),
    )
    .await??;
    let origin = req
        .headers()
        .get("origin")
        .ok_or("missing Origin")?
        .to_str()?;
    if !allowed.iter().any(|a| a == origin) || req.uri().path() != "/" || req.uri().query().is_some() {
        return Err("unexpected origin or path".into());
    }
    // The browser keeps a separate random credential per gateway. Never
    // accept a client-supplied native identity key or trust a Join name.
    let token = timeout(wait, ws.next())
        .await?
        .ok_or("closed before login")??;
    if !token.is_binary() || token.as_payload().len() != 32 {
        return Err("expected 32-byte gateway credential".into());
    }
    let seed = blake3::derive_key("notWeft websocket gateway player v1", token.as_payload());
    let addr = timeout(wait, target(upstream)).await??;
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(SecretKey::from_bytes(&seed))
        .relay_mode(iroh::RelayMode::Disabled)
        .bind()
        .await?;
    let conn = timeout(wait, endpoint.connect(addr, b"weft/1")).await??;
    let (mut send, mut recv) = conn.open_bi().await?;
    let (mut out, mut input) = ws.split();
    // Keep reads in independent futures: a partially read header must
    // survive writes in the other direction.
    let inbound = async {
        while let Some(item) = input.next().await {
            let msg = item?;
            if msg.is_close() {
                break;
            }
            if msg.is_ping() || msg.is_pong() {
                continue;
            }
            let bytes = msg.as_payload();
            if !msg.is_binary() || bytes.len() < 4 || (u32::from_le_bytes(bytes[..4].try_into()?) >> 1) as usize != bytes.len() - 4 {
                return Err::<(), Error>("invalid Weft frame".into());
            }
            send.write_all(bytes).await?;
        }
        Ok(())
    };
    let outbound = async {
        loop {
            let mut h = [0; 4];
            recv.read_exact(&mut h).await?;
            let len = (u32::from_le_bytes(h) >> 1) as usize;
            if len > MAX {
                return Err::<(), Error>("oversized Weft frame".into());
            }
            let mut buf = vec![0; len + 4];
            buf[..4].copy_from_slice(&h);
            recv.read_exact(&mut buf[4..]).await?;
            out.send(Message::binary(buf)).await?;
        }
    };
    let result = tokio::select! { r = inbound => r, r = outbound => r };
    conn.close(0u32.into(), b"bye");
    endpoint.close().await;
    result
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let bind = args.next().unwrap_or_else(|| "127.0.0.1:27183".into());
    let upstream = args.next().unwrap_or_else(|| "127.0.0.1:27182".into());
    let mut origins: Vec<_> = args.collect();
    if origins.is_empty() {
        origins = vec!["http://127.0.0.1:8765".into(), "https://notblubbll.github.io".into()];
    }
    let listener = TcpListener::bind(&bind).await?;
    let slots = Arc::new(tokio::sync::Semaphore::new(32));
    println!("ws://{bind}/ -> {upstream}, origins {origins:?}");
    loop {
        let (tcp, _) = listener.accept().await?;
        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
        let upstream = upstream.clone();
        let origins = origins.clone();
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(e) = serve(tcp, &upstream, &origins).await {
                eprintln!("connection ended: {e}");
            }
        });
    }
}
