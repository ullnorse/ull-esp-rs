//! RFC 6455 WebSocket server upgrade handshake and streaming frame codec.
//!
//! Zero external dependencies and zero heap allocation (`#![no_std]`): SHA-1
//! and Base64 for `Sec-WebSocket-Accept`, HTTP upgrade validation (with
//! same-host `Origin` CSRF protection), word-wise payload unmasking, a
//! compacting streaming [`Receiver`], and unmasked server [`Head`] / [`Packet`]
//! frame builders.

use core::ops::Deref;
use core::str;

use crate::http::{BAD_REQUEST, FORBIDDEN, RequestHead};

/// Maximum payload length of an RFC 6455 control frame (`Ping`, `Pong`, `Close`).
pub const CONTROL_MAX_PAYLOAD: usize = 125;

/// Unsolicited empty `Pong` frame (`FIN=1, opcode=0xA, len=0`).
///
/// Peers ignore unsolicited pongs (RFC 6455 §5.5.3), making this useful as a
/// 2-byte TCP tail-loss probe segment between WebSocket messages.
pub const FILLER: [u8; 2] = [0x8A, 0x00];

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const UPGRADE_PREFIX: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
    Connection: Upgrade\r\nSec-WebSocket-Accept: ";

/// Exact byte length of an [`UpgradeResponse`] (`101 Switching Protocols`).
pub const UPGRADE_RESPONSE_LEN: usize = UPGRADE_PREFIX.len() + 28 + 4;

/// Why an HTTP request could not be upgraded to a WebSocket.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum HandshakeError {
    /// Request was not `GET`, or lacked valid `Upgrade: websocket`,
    /// `Connection: Upgrade`, `Sec-WebSocket-Version: 13`, or
    /// 16-byte Base64 `Sec-WebSocket-Key` headers.
    BadRequest,
    /// An `Origin` header was present and did not match `http://<Host>`.
    Forbidden,
}

impl HandshakeError {
    /// Standard HTTP/1.1 refusal response (`400 Bad Request` or `403 Forbidden`).
    #[must_use]
    pub const fn response(self) -> &'static str {
        match self {
            Self::BadRequest => BAD_REQUEST,
            Self::Forbidden => FORBIDDEN,
        }
    }
}

/// Stack-allocated `HTTP/1.1 101 Switching Protocols` response head.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct UpgradeResponse([u8; UPGRADE_RESPONSE_LEN]);

impl UpgradeResponse {
    fn from_key(client_key: &[u8]) -> Self {
        let accept = accept_key(client_key);
        let mut out = [0u8; UPGRADE_RESPONSE_LEN];
        let (head, rest) = out.split_at_mut(UPGRADE_PREFIX.len());
        let (key_dst, end) = rest.split_at_mut(28);
        head.copy_from_slice(UPGRADE_PREFIX);
        key_dst.copy_from_slice(&accept);
        end.copy_from_slice(b"\r\n\r\n");
        Self(out)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Writes the `101 Switching Protocols` response into `out`, returning the
    /// written slice or `None` if `out.len() < UPGRADE_RESPONSE_LEN`.
    pub fn write_to<'a>(&self, out: &'a mut [u8]) -> Option<&'a [u8]> {
        let dst = out.get_mut(..UPGRADE_RESPONSE_LEN)?;
        dst.copy_from_slice(&self.0);
        Some(dst)
    }
}

impl Deref for UpgradeResponse {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// Validates an RFC 6455 client upgrade request and builds the
/// `101 Switching Protocols` response on the stack.
///
/// Enforces:
/// - `GET` method
/// - Same-host `Origin` check (`Origin: http://<Host>`) whenever `Origin` is
///   present (non-browser tools omitting `Origin` are permitted)
/// - `Upgrade: websocket` token (case-insensitive)
/// - `Connection: Upgrade` token (case-insensitive, including multi-token
///   headers such as `Connection: keep-alive, Upgrade`)
/// - `Sec-WebSocket-Version: 13`
/// - `Sec-WebSocket-Key`: valid 24-character Base64 encoding of a 16-byte nonce
pub fn upgrade(request: &RequestHead<'_>) -> Result<UpgradeResponse, HandshakeError> {
    if request.method != "GET" {
        return Err(HandshakeError::BadRequest);
    }

    // Same-host Origin CSRF check when any Origin header is present.
    let mut origins = request.headers("origin").peekable();
    if origins.peek().is_some() {
        let mut hosts = request.headers("host");
        let Some(host) = hosts.next().filter(|h| !h.is_empty()) else {
            return Err(HandshakeError::Forbidden);
        };
        if hosts.next().is_some() {
            return Err(HandshakeError::Forbidden);
        }
        for origin in origins {
            let Some(origin_host) = strip_http_scheme(origin) else {
                return Err(HandshakeError::Forbidden);
            };
            if !origin_host.eq_ignore_ascii_case(host) {
                return Err(HandshakeError::Forbidden);
            }
        }
    }

    let has_upgrade = request
        .headers("upgrade")
        .flat_map(|v| v.split(','))
        .any(|token| token.trim_ascii().eq_ignore_ascii_case("websocket"));
    if !has_upgrade {
        return Err(HandshakeError::BadRequest);
    }

    let has_connection = request
        .headers("connection")
        .flat_map(|v| v.split(','))
        .any(|token| token.trim_ascii().eq_ignore_ascii_case("upgrade"));
    if !has_connection {
        return Err(HandshakeError::BadRequest);
    }

    let mut versions = request.headers("sec-websocket-version");
    if versions.next() != Some("13") || versions.next().is_some() {
        return Err(HandshakeError::BadRequest);
    }

    let mut keys = request.headers("sec-websocket-key");
    let Some(key) = keys.next().filter(|k| is_valid_ws_key(k)) else {
        return Err(HandshakeError::BadRequest);
    };
    if keys.next().is_some() {
        return Err(HandshakeError::BadRequest);
    }

    Ok(UpgradeResponse::from_key(key.as_bytes()))
}

/// Validates `request` with [`upgrade`] and copies the `101 Switching Protocols`
/// response into `out`, returning `None` inside `Ok` only if
/// `out.len() < UPGRADE_RESPONSE_LEN`.
pub fn upgrade_into<'a>(
    request: &RequestHead<'_>,
    out: &'a mut [u8],
) -> Result<Option<&'a [u8]>, HandshakeError> {
    let response = upgrade(request)?;
    Ok(response.write_to(out))
}

fn strip_http_scheme(origin: &str) -> Option<&str> {
    let prefix = origin.get(..7)?;
    prefix
        .eq_ignore_ascii_case("http://")
        .then_some(&origin[7..])
}

fn is_valid_ws_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    bytes.len() == 24
        && bytes[22] == b'='
        && bytes[23] == b'='
        && bytes[..22].iter().copied().all(is_base64_char)
}

const fn is_base64_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/'
}

/// Computes the 28-byte Base64 `Sec-WebSocket-Accept` value for `client_key`
/// per RFC 6455 §4.2.2 (`Base64(SHA-1(client_key || GUID))`).
#[must_use]
pub fn accept_key(client_key: &[u8]) -> [u8; 28] {
    let mut sha = Sha1::new();
    sha.update(client_key);
    sha.update(WS_GUID);
    base64_encode_20(&sha.finalize())
}

/// Encodes a 20-byte SHA-1 digest into 28 Base64 ASCII bytes (27 chars + `'='`).
fn base64_encode_20(digest: &[u8; 20]) -> [u8; 28] {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = [b'='; 28];
    for (three, four) in digest.chunks(3).zip(out.chunks_mut(4)) {
        let bits =
            three.iter().fold(0u32, |acc, &b| (acc << 8) | u32::from(b)) << (8 * (3 - three.len()));
        for (i, dst) in four.iter_mut().take(three.len() + 1).enumerate() {
            *dst = ALPHABET[((bits >> (18 - 6 * i)) & 0x3F) as usize];
        }
    }
    out
}

/// Minimal FIPS 180-4 SHA-1 implementation for RFC 6455 handshakes.
struct Sha1 {
    state: [u32; 5],
    block: [u8; 64],
    block_len: usize,
    total_bytes: u64,
}

impl Sha1 {
    const fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                sha1_compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;

        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            sha1_compress(&mut self.state, &self.block);
            self.block_len = 0;
        }

        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        sha1_compress(&mut self.state, &self.block);

        let mut digest = [0u8; 20];
        for (dst, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *dst = word.to_be_bytes();
        }
        digest
    }
}

fn sha1_compress(state: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for (dst, chunk) in w[..16].iter_mut().zip(block.as_chunks::<4>().0) {
        *dst = u32::from_be_bytes(*chunk);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }

    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, &word) in w.iter().enumerate() {
        let (f, k) = match i {
            0..20 => ((b & c) | (!b & d), 0x5A82_7999),
            20..40 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..60 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
}

/// RFC 6455 frame opcode.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[repr(u8)]
pub enum Opcode {
    Continue = 0x0,
    Text = 0x1,
    Binary = 0x2,
    Close = 0x8,
    Ping = 0x9,
    Pong = 0xA,
}

impl Opcode {
    const fn from_nibble(nibble: u8) -> Option<Self> {
        Some(match nibble {
            0x0 => Self::Continue,
            0x1 => Self::Text,
            0x2 => Self::Binary,
            0x8 => Self::Close,
            0x9 => Self::Ping,
            0xA => Self::Pong,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn is_control(self) -> bool {
        (self as u8) & 0x08 != 0
    }
}

/// Parsed RFC 6455 frame header.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct FrameHeader {
    pub fin: bool,
    pub opcode: Opcode,
    pub mask_key: Option<[u8; 4]>,
    pub payload_len: u64,
}

impl FrameHeader {
    /// Parses a frame header at the start of `bytes`, returning
    /// `Ok(Some((header, header_len)))`, `Ok(None)` when more bytes are needed,
    /// or `Err(Error::Header)` when RFC 6455 §5.2 / §5.5 header invariants fail.
    pub fn parse(bytes: &[u8]) -> Result<Option<(Self, usize)>, Error> {
        let Some(&b0) = bytes.first() else {
            return Ok(None);
        };
        if b0 & 0x70 != 0 {
            return Err(Error::Header);
        }
        let fin = b0 & 0x80 != 0;
        let opcode = Opcode::from_nibble(b0 & 0x0F).ok_or(Error::Header)?;
        if opcode.is_control() && !fin {
            return Err(Error::Header);
        }

        let Some(&b1) = bytes.get(1) else {
            return Ok(None);
        };
        let masked = b1 & 0x80 != 0;
        let len7 = b1 & 0x7F;
        if opcode.is_control() && len7 > CONTROL_MAX_PAYLOAD as u8 {
            return Err(Error::Header);
        }
        if opcode == Opcode::Close && len7 == 1 {
            return Err(Error::Header);
        }

        let (payload_len, mut pos) = match len7 {
            0..=125 => (u64::from(len7), 2),
            126 => {
                let Some(ext) = bytes.get(2..4) else {
                    return Ok(None);
                };
                let len = u16::from_be_bytes([ext[0], ext[1]]);
                if len < 126 {
                    return Err(Error::Header);
                }
                (u64::from(len), 4)
            }
            127 => {
                let Some(ext) = bytes.get(2..10) else {
                    return Ok(None);
                };
                let len = u64::from_be_bytes([
                    ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                ]);
                if len <= 0xFFFF {
                    return Err(Error::Header);
                }
                (len, 10)
            }
            _ => unreachable!(),
        };

        let mask_key = if masked {
            let Some(m) = bytes.get(pos..pos + 4) else {
                return Ok(None);
            };
            pos += 4;
            Some([m[0], m[1], m[2], m[3]])
        } else {
            None
        };

        Ok(Some((
            Self {
                fin,
                opcode,
                mask_key,
                payload_len,
            },
            pos,
        )))
    }
}

const fn encode_unmasked_header(
    fin: bool,
    opcode: Opcode,
    payload_len: u64,
    out: &mut [u8],
) -> usize {
    out[0] = (if fin { 0x80 } else { 0x00 }) | (opcode as u8);
    if payload_len <= 125 {
        out[1] = payload_len as u8;
        2
    } else if payload_len <= 0xFFFF {
        let [hi, lo] = (payload_len as u16).to_be_bytes();
        out[1] = 126;
        out[2] = hi;
        out[3] = lo;
        4
    } else {
        let ext = payload_len.to_be_bytes();
        out[1] = 127;
        out[2] = ext[0];
        out[3] = ext[1];
        out[4] = ext[2];
        out[5] = ext[3];
        out[6] = ext[4];
        out[7] = ext[5];
        out[8] = ext[6];
        out[9] = ext[7];
        10
    }
}

/// Maximum prefix length that can be coalesced into a [`Head`] alongside the
/// 10-byte worst-case unmasked WebSocket header.
const HEAD_MAX_PREFIX: usize = 22;
const HEAD_CAP: usize = 10 + HEAD_MAX_PREFIX;

/// Unmasked server-to-client WebSocket frame header (plus optional coalesced
/// prefix bytes) to write ahead of a payload slice or fragment.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Head {
    bytes: [u8; HEAD_CAP],
    len: u8,
}

impl Head {
    /// Maximum prefix byte count accepted by [`binary_head_with_prefix`] and
    /// [`fragment_start_head_with_prefix`].
    pub const MAX_PREFIX: usize = HEAD_MAX_PREFIX;

    fn new(fin: bool, opcode: Opcode, prefix: &[u8], body_len: usize) -> Self {
        assert!(
            prefix.len() <= Self::MAX_PREFIX,
            "Head prefix exceeds Head::MAX_PREFIX"
        );
        let total_payload = (prefix.len() as u64).saturating_add(body_len as u64);
        let mut bytes = [0u8; HEAD_CAP];
        let start = encode_unmasked_header(fin, opcode, total_payload, &mut bytes);
        let end = start + prefix.len();
        bytes[start..end].copy_from_slice(prefix);
        Self {
            bytes,
            len: end as u8,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

impl Deref for Head {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Unmasked unfragmented binary frame header (`FIN=1, opcode=0x2`) for
/// `payload_len` bytes.
#[must_use]
pub fn binary_head(payload_len: usize) -> Head {
    Head::new(true, Opcode::Binary, &[], payload_len)
}

/// Unmasked unfragmented binary frame header (`FIN=1, opcode=0x2`) coalesced
/// with `prefix` (`prefix.len() <= Head::MAX_PREFIX`), announcing
/// `prefix.len() + body_len` total payload bytes.
#[must_use]
pub fn binary_head_with_prefix(prefix: &[u8], body_len: usize) -> Head {
    Head::new(true, Opcode::Binary, prefix, body_len)
}

/// Unmasked unfragmented UTF-8 text frame header (`FIN=1, opcode=0x1`) for
/// `payload_len` bytes.
#[must_use]
pub fn text_head(payload_len: usize) -> Head {
    Head::new(true, Opcode::Text, &[], payload_len)
}

/// First fragment header of a binary message (`FIN=0, opcode=0x2`) for an
/// initial fragment of `payload_len` bytes.
#[must_use]
pub fn fragment_start_head(payload_len: usize) -> Head {
    Head::new(false, Opcode::Binary, &[], payload_len)
}

/// First fragment header of a binary message (`FIN=0, opcode=0x2`) coalesced
/// with `prefix` (`prefix.len() <= Head::MAX_PREFIX`), announcing
/// `prefix.len() + chunk_len` bytes in the initial fragment.
#[must_use]
pub fn fragment_start_head_with_prefix(prefix: &[u8], chunk_len: usize) -> Head {
    Head::new(false, Opcode::Binary, prefix, chunk_len)
}

/// Middle continuation fragment header (`FIN=0, opcode=0x0`) for `payload_len`
/// bytes.
#[must_use]
pub fn fragment_continue_head(payload_len: usize) -> Head {
    Head::new(false, Opcode::Continue, &[], payload_len)
}

/// Final continuation fragment header (`FIN=1, opcode=0x0`) for `payload_len`
/// bytes.
#[must_use]
pub fn fragment_end_head(payload_len: usize) -> Head {
    Head::new(true, Opcode::Continue, &[], payload_len)
}

/// Complete unmasked small WebSocket frame (`<= 125` payload bytes), suitable
/// for `Pong`, `Close`, and compact binary control messages.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Packet {
    bytes: [u8; 2 + CONTROL_MAX_PAYLOAD],
    len: u8,
}

impl Packet {
    fn new(opcode: Opcode, body: &[u8]) -> Self {
        let take = body.len().min(CONTROL_MAX_PAYLOAD);
        let mut bytes = [0u8; 2 + CONTROL_MAX_PAYLOAD];
        let start = encode_unmasked_header(true, opcode, take as u64, &mut bytes);
        let end = start + take;
        bytes[start..end].copy_from_slice(&body[..take]);
        Self {
            bytes,
            len: end as u8,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

impl Deref for Packet {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Unmasked `Pong` control frame (`FIN=1, opcode=0xA`) echoing `payload`
/// (clamped to [`CONTROL_MAX_PAYLOAD`] = 125 bytes).
#[must_use]
pub fn pong_packet(payload: &[u8]) -> Packet {
    Packet::new(Opcode::Pong, payload)
}

/// Unmasked `Close` control frame (`FIN=1, opcode=0x8`) carrying an optional
/// 2-byte big-endian status `code`.
#[must_use]
pub fn close_packet(code: Option<u16>) -> Packet {
    match code {
        Some(code) => Packet::new(Opcode::Close, &code.to_be_bytes()),
        None => Packet::new(Opcode::Close, &[]),
    }
}

/// Unmasked unfragmented `Binary` frame (`FIN=1, opcode=0x2`) for small payloads
/// up to [`CONTROL_MAX_PAYLOAD`] (125 bytes).
#[must_use]
pub fn binary_packet(payload: &[u8]) -> Packet {
    Packet::new(Opcode::Binary, payload)
}

/// XORs `payload` in place with a 4-byte RFC 6455 masking key using 32-bit
/// word-wise chunks, handling arbitrary slice alignment and tail lengths.
pub fn unmask_in_place(payload: &mut [u8], mask_key: [u8; 4]) {
    let mask_word = u32::from_ne_bytes(mask_key);
    let (chunks, tail) = payload.as_chunks_mut::<4>();
    for chunk in chunks {
        *chunk = (u32::from_ne_bytes(*chunk) ^ mask_word).to_ne_bytes();
    }
    for (byte, mask) in tail.iter_mut().zip(mask_key) {
        *byte ^= mask;
    }
}

/// Protocol violation detected on a client-to-server WebSocket stream.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Error {
    /// Invalid opcode, non-zero RSV bits, fragmented/oversized control frame,
    /// 1-byte `Close` payload, or non-minimal length encoding (RFC 6455 §5.2).
    Header,
    /// Client frame was not masked (RFC 6455 §5.1).
    Unmasked,
    /// Payload length exceeded `MAX_PAYLOAD`.
    TooLong,
    /// Fragmented client data frame (`FIN=0` or `Continue`).
    Unsupported,
    /// `Text` frame payload was not valid UTF-8 (RFC 6455 §8.1).
    InvalidUtf8,
}

/// One decoded frame or control-frame action from [`Receiver::next_frame`].
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum Frame<'a> {
    /// Unfragmented binary message (`FIN=1, opcode=0x2`), unmasked in place.
    Binary(&'a [u8]),
    /// Unfragmented UTF-8 text message (`FIN=1, opcode=0x1`), unmasked in place.
    Text(&'a str),
    /// Client `Ping` (`0x9`): write this `Pong` [`Packet`] back to the socket.
    Ping(Packet),
    /// Client `Close` (`0x8`): write this echoed `Close` [`Packet`] and close.
    Close(Packet),
}

const fn max_frame_len(max_payload: usize) -> usize {
    let header = if max_payload <= 125 {
        6
    } else if max_payload <= 0xFFFF {
        8
    } else {
        14
    };
    let total = header + max_payload;
    if total < 14 { 14 } else { total }
}

/// Decoded frame span returned by [`Receiver::next_frame_span`] so callers
/// (such as async socket readers) can drop the `&mut Receiver` borrow across
/// `.await` points before slicing the payload.
#[doc(hidden)]
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum FrameSpan {
    Binary(usize, usize),
    Text(usize, usize),
    Ping(Packet),
    Close(Packet),
}

/// Compacting streaming server-side WebSocket frame receiver accepting client
/// payloads up to `MAX_PAYLOAD` bytes.
///
/// Read socket bytes into [`space`](Self::space), report the byte count to
/// [`advance`](Self::advance), and drain frames with
/// [`next_frame`](Self::next_frame) until it returns `Ok(None)`.
#[derive(Debug)]
pub struct Receiver<const MAX_PAYLOAD: usize = CONTROL_MAX_PAYLOAD> {
    buf: [[u8; MAX_PAYLOAD]; 3],
    pos: usize,
    len: usize,
}

impl<const MAX_PAYLOAD: usize> Default for Receiver<MAX_PAYLOAD> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const MAX_PAYLOAD: usize> Receiver<MAX_PAYLOAD> {
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(MAX_PAYLOAD >= 5, "Receiver MAX_PAYLOAD must be at least 5");
        }
        Self {
            buf: [[0u8; MAX_PAYLOAD]; 3],
            pos: 0,
            len: 0,
        }
    }

    fn buf(&self) -> &[u8] {
        self.buf.as_flattened()
    }

    fn buf_mut(&mut self) -> &mut [u8] {
        self.buf.as_flattened_mut()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn payload(&self, start: usize, end: usize) -> &[u8] {
        &self.buf()[start..end]
    }

    /// Free buffer slice for reading from the TCP socket. Never empty once
    /// [`next_frame`](Self::next_frame) has returned `Ok(None)`.
    #[must_use]
    pub fn space(&mut self) -> &mut [u8] {
        let min_free = max_frame_len(MAX_PAYLOAD);
        let cap = self.buf().len();
        if self.pos == self.len {
            self.pos = 0;
            self.len = 0;
        } else if self.pos > 0 && cap - self.len < min_free {
            let pos = self.pos;
            let len = self.len;
            self.buf_mut().copy_within(pos..len, 0);
            self.len -= pos;
            self.pos = 0;
        }
        let len = self.len;
        &mut self.buf_mut()[len..]
    }

    /// Records that `count` bytes were written at the start of [`space`](Self::space).
    pub fn advance(&mut self, count: usize) {
        let cap = self.buf().len();
        self.len = cap.min(self.len + count);
    }

    #[doc(hidden)]
    pub fn next_frame_span(&mut self) -> Result<Option<FrameSpan>, Error> {
        loop {
            let unread = &self.buf()[self.pos..self.len];
            let Some((header, header_len)) = FrameHeader::parse(unread)? else {
                return Ok(None);
            };
            let Some(mask_key) = header.mask_key else {
                return Err(Error::Unmasked);
            };
            if header.payload_len > MAX_PAYLOAD as u64 || header.payload_len >> 63 != 0 {
                return Err(Error::TooLong);
            }
            let payload_len = header.payload_len as usize;
            if !header.fin || header.opcode == Opcode::Continue {
                return Err(Error::Unsupported);
            }
            let frame_end = header_len + payload_len;
            if frame_end > unread.len() {
                return Ok(None);
            }

            let payload_start = self.pos + header_len;
            let payload_end = self.pos + frame_end;
            self.pos = payload_end;
            if self.pos == self.len {
                self.pos = 0;
                self.len = 0;
            }
            unmask_in_place(&mut self.buf_mut()[payload_start..payload_end], mask_key);

            if header.opcode == Opcode::Pong {
                continue;
            }

            let payload = &self.buf()[payload_start..payload_end];
            return match header.opcode {
                Opcode::Binary => Ok(Some(FrameSpan::Binary(payload_start, payload_end))),
                Opcode::Text => {
                    let _ = str::from_utf8(payload).map_err(|_| Error::InvalidUtf8)?;
                    Ok(Some(FrameSpan::Text(payload_start, payload_end)))
                }
                Opcode::Ping => Ok(Some(FrameSpan::Ping(pong_packet(payload)))),
                Opcode::Close => {
                    // Echo the 2-byte status code only (RFC 6455 §5.5.1).
                    let code = if payload.len() >= 2 {
                        Some(u16::from_be_bytes([payload[0], payload[1]]))
                    } else {
                        None
                    };
                    Ok(Some(FrameSpan::Close(close_packet(code))))
                }
                Opcode::Continue | Opcode::Pong => unreachable!(),
            };
        }
    }

    /// Decodes the next client frame, returning `Ok(None)` when more socket
    /// bytes are required. Incoming `Pong` frames are silently consumed per
    /// RFC 6455 §5.5.3.
    pub fn next_frame(&mut self) -> Result<Option<Frame<'_>>, Error> {
        let Some(span) = self.next_frame_span()? else {
            return Ok(None);
        };
        Ok(Some(match span {
            FrameSpan::Binary(start, end) => Frame::Binary(self.payload(start, end)),
            FrameSpan::Text(start, end) => {
                let text =
                    str::from_utf8(self.payload(start, end)).map_err(|_| Error::InvalidUtf8)?;
                Frame::Text(text)
            }
            FrameSpan::Ping(pkt) => Frame::Ping(pkt),
            FrameSpan::Close(pkt) => Frame::Close(pkt),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{parse_request_head, parse_response_head};

    const SAFARI: &str = "GET /ws HTTP/1.1\r\nHost: 192.168.4.1\r\nOrigin: http://192.168.4.1\r\n\
        Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";

    #[test]
    fn sha1_matches_fips_180_4_vectors_across_block_boundaries() {
        let digest = |input: &[u8]| {
            let mut sha = Sha1::new();
            sha.update(input);
            sha.finalize()
        };
        assert_eq!(
            digest(b""),
            [
                0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60,
                0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09,
            ]
        );
        assert_eq!(
            digest(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
            ]
        );
        // 56 bytes exercises the > 56 padding spillover into an extra block.
        assert_eq!(
            digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            [
                0x84, 0x98, 0x3e, 0x44, 0x1c, 0x3b, 0xd2, 0x6e, 0xba, 0xae, 0x4a, 0xa1, 0xf9, 0x51,
                0x29, 0xe5, 0xe5, 0x46, 0x70, 0xf1,
            ]
        );
        // Exact 55-byte (single-block boundary) and 64-byte inputs, fed byte-by-byte.
        for len in [55usize, 56, 63, 64, 65, 128] {
            let msg: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(13)).collect();
            let whole = digest(&msg);
            let mut incremental = Sha1::new();
            for b in &msg {
                incremental.update(core::slice::from_ref(b));
            }
            assert_eq!(incremental.finalize(), whole, "len {len}");
        }
    }

    #[test]
    fn rfc_6455_accept_key_and_upgrade_handshake() {
        assert_eq!(
            &accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );

        let head = parse_request_head(SAFARI.as_bytes()).unwrap().unwrap();
        let response = upgrade(&head).expect("valid RFC 6455 handshake");
        let text = str::from_utf8(response.as_bytes()).unwrap();
        assert!(text.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(text.ends_with("\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"));

        let parsed = parse_response_head(&response).unwrap().unwrap();
        assert_eq!(parsed.status, 101);
        assert_eq!(parsed.header("upgrade"), Some("websocket"));
        assert_eq!(parsed.header("connection"), Some("Upgrade"));
        assert_eq!(
            parsed.header("sec-websocket-accept"),
            Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
        );

        // Firefox-style multi-token Connection header + stack buffer write_to.
        let firefox = SAFARI.replace("Connection: Upgrade", "Connection: keep-alive, Upgrade");
        let ff_head = parse_request_head(firefox.as_bytes()).unwrap().unwrap();
        let mut stack_buf = [0u8; UPGRADE_RESPONSE_LEN];
        let written = upgrade_into(&ff_head, &mut stack_buf)
            .unwrap()
            .expect("fits");
        assert_eq!(written, response.as_bytes());
        assert!(
            upgrade_into(&ff_head, &mut [0u8; UPGRADE_RESPONSE_LEN - 1])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn origin_csrf_protection_rejects_cross_origin_and_allows_cli_tools() {
        for bad_origin in [
            "http://evil.example",
            "https://192.168.4.1",
            "http://192.168.4.1:8080",
            "null",
            "",
        ] {
            let raw = SAFARI.replace("http://192.168.4.1", bad_origin);
            let head = parse_request_head(raw.as_bytes()).unwrap().unwrap();
            let err = upgrade(&head).unwrap_err();
            assert_eq!(err, HandshakeError::Forbidden, "origin={bad_origin}");
            assert_eq!(err.response(), FORBIDDEN);
        }

        // Duplicate Origin header smuggling is refused.
        let smuggled = SAFARI.replace(
            "Origin: http://192.168.4.1\r\n",
            "Origin: http://192.168.4.1\r\nOrigin: http://evil.example\r\n",
        );
        let smuggled_head = parse_request_head(smuggled.as_bytes()).unwrap().unwrap();
        assert_eq!(upgrade(&smuggled_head), Err(HandshakeError::Forbidden));

        // Missing Host when Origin is present is refused.
        let no_host = SAFARI.replace("Host: 192.168.4.1\r\n", "");
        let no_host_head = parse_request_head(no_host.as_bytes()).unwrap().unwrap();
        assert_eq!(upgrade(&no_host_head), Err(HandshakeError::Forbidden));

        // Case-insensitive scheme/host match succeeds.
        let upper = SAFARI.replace("http://192.168.4.1", "HTTP://192.168.4.1");
        let upper_head = parse_request_head(upper.as_bytes()).unwrap().unwrap();
        assert!(upgrade(&upper_head).is_ok());

        // Non-browser tool without Origin header is allowed.
        let tool = SAFARI.replace("Origin: http://192.168.4.1\r\n", "");
        let tool_head = parse_request_head(tool.as_bytes()).unwrap().unwrap();
        assert!(upgrade(&tool_head).is_ok());
    }

    #[test]
    fn invalid_upgrade_headers_and_methods_are_refused() {
        for (from, to) in [
            ("GET /ws", "POST /ws"),
            ("Upgrade: websocket\r\n", ""),
            ("Upgrade: websocket", "Upgrade: h2c"),
            ("Connection: Upgrade\r\n", ""),
            ("Connection: Upgrade", "Connection: keep-alive"),
            ("Sec-WebSocket-Version: 13", "Sec-WebSocket-Version: 8"),
            ("dGhlIHNhbXBsZSBub25jZQ==", "short"),
            ("dGhlIHNhbXBsZSBub25jZQ==", "abcdefghijklmnopqrstuvwx"),
            ("dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25jZ==="),
            (
                "dGhlIHNhbXBsZSBub25jZQ==",
                "dGhlIHNhbXBsZSBub25jZQ==".replace('d', "$").as_str(),
            ),
        ] {
            let raw = SAFARI.replace(from, to);
            let head = parse_request_head(raw.as_bytes()).unwrap().unwrap();
            let err = upgrade(&head).unwrap_err();
            assert_eq!(err, HandshakeError::BadRequest, "{from} -> {to}");
            assert_eq!(err.response(), BAD_REQUEST);
        }
    }

    #[test]
    fn unmask_in_place_handles_arbitrary_alignments_and_tail_lengths() {
        let mask = [0x37, 0xFA, 0x21, 0x3D];
        // RFC 6455 §1.3 masked "Hello" example.
        let mut rfc_hello = [0x7F, 0x9F, 0x4D, 0x51, 0x58];
        unmask_in_place(&mut rfc_hello, mask);
        assert_eq!(&rfc_hello, b"Hello");

        // Exercise every alignment offset 0..8 and payload lengths 0..=140.
        let mut backing = [0u8; 256];
        for offset in 0..8 {
            for len in 0..=140 {
                let original: Vec<u8> = (0..len).map(|i| (i * 29 + offset * 7) as u8).collect();
                let slice = &mut backing[offset..offset + len];
                for (i, dst) in slice.iter_mut().enumerate() {
                    *dst = original[i] ^ mask[i % 4];
                }
                unmask_in_place(slice, mask);
                assert_eq!(slice, original.as_slice(), "offset={offset} len={len}");
            }
        }
    }

    fn client_frame(first: u8, body: &[u8]) -> Vec<u8> {
        let mask = [0x12, 0x34, 0x56, 0x78];
        let mut out = Vec::new();
        out.push(first);
        if body.len() <= 125 {
            out.push(0x80 | body.len() as u8);
        } else if body.len() <= 0xFFFF {
            out.push(0x80 | 126);
            out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(body.len() as u64).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        out.extend(body.iter().zip(mask.iter().cycle()).map(|(b, m)| b ^ m));
        out
    }

    fn feed<const N: usize>(receiver: &mut Receiver<N>, bytes: &[u8]) {
        receiver.space()[..bytes.len()].copy_from_slice(bytes);
        receiver.advance(bytes.len());
    }

    #[test]
    fn frames_arrive_in_any_chunk_size_and_extended_payload_capacity() {
        let payloads: [&[u8]; 5] = [
            b"",
            &[0x82, 0, 0, 0, 1, 0, 0, 0],
            b"ping-payload-17b!",
            &[0xAA; 125],
            &[0x5A; 200],
        ];
        let mut wire = Vec::new();
        for p in payloads {
            wire.extend(client_frame(0x82, p));
        }
        wire.extend(client_frame(0x81, b"hello utf-8"));
        // Interleaved unsolicited client Pong is skipped transparently.
        wire.extend(client_frame(0x8A, b"ignored"));

        for piece in [1, 2, 3, 7, 19, 64, 131, wire.len()] {
            let mut receiver = Receiver::<256>::new();
            let mut binary = Vec::new();
            let mut texts = Vec::new();
            let mut cursor = 0;
            while cursor < wire.len() {
                let space = receiver.space();
                assert!(!space.is_empty());
                let take = space.len().min(piece).min(wire.len() - cursor);
                space[..take].copy_from_slice(&wire[cursor..cursor + take]);
                receiver.advance(take);
                cursor += take;
                while let Some(frame) = receiver.next_frame().expect("valid stream") {
                    match frame {
                        Frame::Binary(b) => binary.push(b.to_vec()),
                        Frame::Text(t) => texts.push(t.to_owned()),
                        other => panic!("unexpected {other:?}"),
                    }
                }
            }
            let expected: Vec<Vec<u8>> = payloads.iter().map(|p| p.to_vec()).collect();
            assert_eq!(binary, expected, "piece={piece}");
            assert_eq!(texts, ["hello utf-8"], "piece={piece}");
        }
    }

    #[test]
    fn broken_unmasked_oversized_and_fragmented_client_streams_are_refused() {
        let fragmented = client_frame(0x02, &[0x81]);
        let cont = client_frame(0x80, &[0x81]);
        let bad_utf8 = client_frame(0x81, &[0xFF, 0xFE]);
        let one_byte_close = client_frame(0x88, &[0x03]);
        let cases: &[(&[u8], Error)] = &[
            (&[0x82, 0x04], Error::Unmasked),
            (&[0xF2, 0x84], Error::Header),
            (&[0x83, 0x84], Error::Header),
            (&[0x09, 0x80, 1, 2, 3, 4], Error::Header), // fragmented Ping (FIN=0)
            (&[0x89, 0xFE, 0x00, 126, 1, 2, 3, 4], Error::Header), // Ping > 125 bytes
            (&one_byte_close, Error::Header),           // 1-byte Close payload
            (&[0x82, 0xFE, 0xFF, 0xFF, 0, 0, 0, 0], Error::TooLong),
            (
                &[
                    0x82, 0xFF, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0,
                ],
                Error::TooLong,
            ),
            (&fragmented, Error::Unsupported),
            (&cont, Error::Unsupported),
            (&bad_utf8, Error::InvalidUtf8),
        ];
        for &(bytes, expected) in cases {
            let mut receiver = Receiver::<125>::new();
            feed(&mut receiver, bytes);
            assert_eq!(
                receiver.next_frame().expect_err("must reject"),
                expected,
                "{bytes:02x?}"
            );
        }

        // Small custom MAX_PAYLOAD rejects 17-byte payload.
        assert!(
            core::mem::size_of::<Receiver<CONTROL_MAX_PAYLOAD>>()
                <= 3 * CONTROL_MAX_PAYLOAD + 3 * core::mem::size_of::<usize>()
        );
        let mut tiny = Receiver::<16>::new();
        feed(&mut tiny, &client_frame(0x82, &[0u8; 16]));
        assert_eq!(
            tiny.next_frame().unwrap(),
            Some(Frame::Binary(&[0u8; 16][..]))
        );
        feed(&mut tiny, &client_frame(0x82, &[0u8; 17]));
        assert_eq!(tiny.next_frame(), Err(Error::TooLong));
    }

    #[test]
    fn non_minimal_extended_lengths_are_refused() {
        // 16-bit extended length (126) encoding 4 bytes (< 126).
        let len16 = [0x82, 0xFE, 0x00, 0x04, 0x12, 0x34, 0x56, 0x78, 0, 0, 0, 0];
        let mut receiver = Receiver::<512>::new();
        feed(&mut receiver, &len16);
        assert_eq!(receiver.next_frame(), Err(Error::Header));

        // 64-bit extended length (127) encoding 125 bytes (<= 65535).
        let mut len64 = vec![0x82, 0xFF, 0, 0, 0, 0, 0, 0, 0, 125, 0x12, 0x34, 0x56, 0x78];
        len64.resize(len64.len() + 125, 0);
        let mut receiver = Receiver::<512>::new();
        feed(&mut receiver, &len64);
        assert_eq!(receiver.next_frame(), Err(Error::Header));

        // 64-bit extended length (127) encoding 65535 bytes (still fits in 16-bit!).
        let non_min_65535 = [
            0x82, 0xFF, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0x12, 0x34, 0x56, 0x78,
        ];
        let mut receiver = Receiver::<512>::new();
        feed(&mut receiver, &non_min_65535);
        assert_eq!(receiver.next_frame(), Err(Error::Header));
    }

    #[test]
    fn control_frames_produce_pong_and_close_echo_packets() {
        assert_eq!(*pong_packet(&[]), FILLER);

        let mut receiver = Receiver::<125>::new();
        let long = [7u8; 125];
        feed(&mut receiver, &client_frame(0x89, &long));
        let Some(Frame::Ping(pong)) = receiver.next_frame().unwrap() else {
            panic!("expected Ping");
        };
        assert_eq!(pong[..2], [0x8A, 125]);
        assert_eq!(pong[2..], long);

        feed(
            &mut receiver,
            &client_frame(0x88, &[0x03, 0xE9, b'b', b'y', b'e']),
        );
        let Some(Frame::Close(close)) = receiver.next_frame().unwrap() else {
            panic!("expected Close");
        };
        assert_eq!(*close, [0x88, 2, 0x03, 0xE9]);

        feed(&mut receiver, &client_frame(0x88, &[]));
        let Some(Frame::Close(empty_close)) = receiver.next_frame().unwrap() else {
            panic!("expected empty Close");
        };
        assert_eq!(*empty_close, [0x88, 0]);
    }

    #[test]
    fn pipelined_and_partial_frames_advance_and_compact_cursor() {
        let mut wire = Vec::new();
        for round in 0..40u32 {
            for size in [1usize, 4, 8, 19, 63] {
                let body: Vec<u8> = (0..size)
                    .map(|i| (round as u8).wrapping_add(i as u8))
                    .collect();
                wire.extend(client_frame(0x82, &body));
            }
            let ping_len = (round as usize * 17) % (CONTROL_MAX_PAYLOAD + 1);
            let ping_body: Vec<u8> = (0..ping_len).map(|i| (i as u8).wrapping_mul(37)).collect();
            wire.extend(client_frame(0x89, &ping_body));
        }

        for chunk_size in [7, 19, 64, 131, 200] {
            let mut receiver = Receiver::<125>::new();
            let mut cursor = 0;
            let mut binaries = 0usize;
            let mut pongs = 0usize;
            while cursor < wire.len() {
                let space = receiver.space();
                assert!(!space.is_empty());
                let take = space.len().min(chunk_size).min(wire.len() - cursor);
                space[..take].copy_from_slice(&wire[cursor..cursor + take]);
                receiver.advance(take);
                cursor += take;
                while let Some(frame) = receiver.next_frame().expect("valid stream") {
                    match frame {
                        Frame::Binary(_) => binaries += 1,
                        Frame::Ping(pkt) => {
                            assert_eq!(pkt[0], 0x8A);
                            pongs += 1;
                        }
                        other => panic!("unexpected {other:?}"),
                    }
                }
            }
            assert_eq!(binaries, 40 * 5, "chunk_size={chunk_size}");
            assert_eq!(pongs, 40, "chunk_size={chunk_size}");
        }
    }

    #[test]
    fn random_bytes_neither_panic_nor_leave_space_empty() {
        let mut state = 1u32;
        for _ in 0..10_000 {
            let mut receiver = Receiver::<125>::new();
            for _ in 0..4 {
                let space = receiver.space();
                assert!(!space.is_empty());
                let count = space.len();
                for byte in space.iter_mut() {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *byte = (state >> 24) as u8;
                }
                if state & 1 == 0 {
                    space[0] = 0x82;
                    space[1] |= 0x80;
                }
                receiver.advance(count);
                let failed = loop {
                    match receiver.next_frame() {
                        Ok(Some(_)) => {}
                        Ok(None) => break false,
                        Err(_) => break true,
                    }
                };
                if failed {
                    break;
                }
            }
        }
    }

    /// Reassembles unmasked server-to-client frames and enforces RFC 6455 §5.4
    /// fragmentation rules.
    fn reassemble_server_stream(mut wire: &[u8]) -> Vec<(Opcode, Vec<u8>)> {
        let mut messages = Vec::new();
        let mut partial: Option<(Opcode, Vec<u8>)> = None;
        while !wire.is_empty() {
            let (header, start) = FrameHeader::parse(wire).unwrap().expect("complete frame");
            assert!(header.mask_key.is_none(), "server frames must be unmasked");
            let end = start + header.payload_len as usize;
            let payload = &wire[start..end];
            wire = &wire[end..];

            match header.opcode {
                Opcode::Binary | Opcode::Text => {
                    assert!(
                        partial.is_none(),
                        "data frame interleaved inside open fragmented message"
                    );
                    if header.fin {
                        messages.push((header.opcode, payload.to_vec()));
                    } else {
                        partial = Some((header.opcode, payload.to_vec()));
                    }
                }
                Opcode::Continue => {
                    let (_, buf) = partial
                        .as_mut()
                        .expect("Continue frame without open fragmented message");
                    buf.extend_from_slice(payload);
                    if header.fin {
                        messages.push(partial.take().unwrap());
                    }
                }
                Opcode::Close | Opcode::Ping | Opcode::Pong => {
                    assert!(header.fin, "control frames must have FIN=1");
                }
            }
        }
        assert!(partial.is_none(), "unterminated fragmented message");
        messages
    }

    #[test]
    fn server_binary_and_fragment_heads_encode_all_length_tiers_and_reassemble() {
        for payload_len in [0usize, 125, 126, 65_535, 65_536, 200_000] {
            let head = binary_head(payload_len);
            let expected_head_len = if payload_len <= 125 {
                2
            } else if payload_len <= 65_535 {
                4
            } else {
                10
            };
            assert_eq!(head.len(), expected_head_len);
            let (parsed, used) = FrameHeader::parse(&head).unwrap().unwrap();
            assert_eq!(used, expected_head_len);
            assert!(parsed.fin);
            assert_eq!(parsed.opcode, Opcode::Binary);
            assert_eq!(parsed.payload_len, payload_len as u64);
        }

        // Fragmented cut-through stream with coalesced 16-byte prefix, middle
        // fragment, control Pong (`FILLER`) interleaved mid-fragment (legal per
        // RFC 6455 §5.4!), final fragment + trailer, and subsequent messages.
        let prefix = [0x04u8; 16];
        let body: Vec<u8> = (0..18_500usize).map(|i| (i % 251) as u8).collect();
        let (c0, rest) = body.split_at(4_096);
        let (c1, tail) = rest.split_at(12_288);

        let mut wire = Vec::new();
        let h0 = fragment_start_head_with_prefix(&prefix, c0.len());
        assert_eq!(h0[0], 0x02);
        wire.extend_from_slice(&h0);
        wire.extend_from_slice(c0);

        // Unsolicited Pong probe mid-stream is allowed between fragments.
        wire.extend_from_slice(&FILLER);

        let h1 = fragment_continue_head(c1.len());
        assert_eq!(h1[0], 0x00);
        wire.extend_from_slice(&h1);
        wire.extend_from_slice(c1);

        let h2 = fragment_end_head(tail.len() + 1);
        assert_eq!(h2[0], 0x80);
        wire.extend_from_slice(&h2);
        wire.extend_from_slice(tail);
        wire.push(0x00); // valid trailer

        // Unprefixed 2-fragment message + small binary_packet + text_head.
        wire.extend_from_slice(&fragment_start_head(3));
        wire.extend_from_slice(b"abc");
        wire.extend_from_slice(&fragment_end_head(2));
        wire.extend_from_slice(b"de");

        wire.extend_from_slice(&binary_packet(&[1, 2, 3, 4]));
        wire.extend_from_slice(&text_head(2));
        wire.extend_from_slice(b"ok");

        let msgs = reassemble_server_stream(&wire);
        assert_eq!(msgs.len(), 4);

        let mut expected_stream = prefix.to_vec();
        expected_stream.extend_from_slice(&body);
        expected_stream.push(0x00);
        assert_eq!(msgs[0], (Opcode::Binary, expected_stream));
        assert_eq!(msgs[1], (Opcode::Binary, b"abcde".to_vec()));
        assert_eq!(msgs[2], (Opcode::Binary, vec![1, 2, 3, 4]));
        assert_eq!(msgs[3], (Opcode::Text, b"ok".to_vec()));
    }
}
