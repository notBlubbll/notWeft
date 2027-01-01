//! The browser owns the socket. Drain it from the game loop, never block
//! winit or enter the engine recursively from a WebSocket callback.
use super::{ClientConn, MAX_MESSAGE, ToClient, ToServer, codec, p2p};
use codec::Wire;
use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use std::cell::RefCell;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_name = weftConnect)]
    fn connect(address: &str, hello: &[u8]) -> Result<u32, JsValue>;
    #[wasm_bindgen(js_name = weftReceive)]
    fn receive(id: u32) -> Option<Vec<u8>>;
    #[wasm_bindgen(js_name = weftSocketState)]
    fn state(id: u32) -> i32;
    #[wasm_bindgen(js_name = weftSend)]
    fn send(id: u32, bytes: &[u8]) -> bool;
    #[wasm_bindgen(js_name = weftClose)]
    fn close(id: u32);
    #[wasm_bindgen(js_name = weftDirectJoin)]
    pub fn direct_join() -> Option<String>;
}

struct Session {
    id: u32,
    hello: bool,
    tx: Sender<ToClient>,
    rx: Receiver<ToServer>,
}

thread_local! {
    static SOCKET: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn packet(mut data: Vec<u8>) -> Vec<u8> {
    let len = data.len();
    data.resize(len + 4, 0);
    data.copy_within(..len, 4);
    data[..4].copy_from_slice(&((len as u32) << 1).to_le_bytes());
    data
}

fn unpack(frame: &[u8]) -> Result<Vec<u8>, String> {
    let (header, bytes) = frame
        .split_first_chunk::<4>()
        .ok_or("short WebSocket frame")?;
    let header = u32::from_le_bytes(*header);
    if bytes.len() > MAX_MESSAGE || bytes.len() != (header >> 1) as usize {
        return Err("invalid WebSocket frame length".into());
    }
    if header & 1 == 0 {
        return Ok(bytes.to_vec());
    }
    let size = bytes.first_chunk::<4>().ok_or("short compressed frame")?;
    if u32::from_le_bytes(*size) as usize > MAX_MESSAGE {
        return Err("oversized compressed frame".into());
    }
    lz4_flex::decompress_size_prepended(bytes).map_err(|e| e.to_string())
}

pub(super) fn join(address: &str) -> Result<ClientConn, String> {
    let mut hello = codec::W::default();
    (p2p::PROTOCOL, p2p::content_hash()).put(&mut hello);
    p2p::VERSION.to_string().put(&mut hello);
    let id = connect(address.trim(), &packet(hello.0)).map_err(|e| {
        e.as_string()
            .unwrap_or_else(|| "Invalid WebSocket address".into())
    })?;
    let (outgoing, rx) = unbounded();
    let (tx, incoming) = unbounded();
    SOCKET.with_borrow_mut(|s| *s = Some(Session { id, hello: false, tx, rx }));
    Ok(ClientConn::new(outgoing, incoming))
}

impl Drop for Session {
    fn drop(&mut self) {
        close(self.id);
    }
}

impl Session {
    fn pump(&mut self) -> Result<bool, String> {
        // Bound decoding work so a chunk burst cannot starve the next frame.
        for _ in 0..512 {
            let Some(frame) = receive(self.id) else { break };
            let data = unpack(&frame)?;
            if !self.hello {
                if !data.is_empty() {
                    return Err(String::from_utf8_lossy(&data).into_owned());
                }
                self.hello = true;
                log::info!("WebSocket: Weft handshake accepted");
            } else {
                let msg = codec::decode_client(&data).ok_or("invalid Weft server packet")?;
                if self.tx.send(msg).is_err() {
                    return Ok(false);
                }
            }
        }
        for _ in 0..512 {
            match state(self.id) {
                -1 => return Err("WebSocket closed. Check gateway, Origin and TLS settings.".into()),
                1 if self.hello => {}
                _ => break,
            }
            match self.rx.try_recv() {
                Ok(msg) => {
                    let bytes = codec::encode_server(&msg);
                    if bytes.len() > MAX_MESSAGE || !send(self.id, &packet(bytes)) {
                        return Err("WebSocket send failed".into());
                    }
                }
                Err(TryRecvError::Disconnected) => return Ok(false),
                Err(TryRecvError::Empty) => break,
            }
        }
        Ok(true)
    }
}

pub(crate) fn step() {
    SOCKET.with_borrow_mut(|slot| {
        let Some(s) = slot else { return };
        match s.pump() {
            Ok(true) => return,
            Ok(false) => {}
            Err(reason) => {
                let _ = s.tx.send(ToClient::Disconnect(reason));
            }
        }
        *slot = None;
    });
}
