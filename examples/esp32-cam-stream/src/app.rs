//! ESP32-CAM over HTTP: `/stream` is MJPEG, `/jpg` one JPEG, `/stats` the
//! capture and memory counters, `/set?size=vga&q=10` changes the frame size
//! and JPEG quality, `/set?camera=off` powers the sensor down and `/blast?kib=N`
//! sends N KiB of filler to measure raw TCP throughput. Wi-Fi comes from the settings saved on the board, from
//! `~/.config/ull-esp/device.env`, or from setup mode (`ull-setup-xxxx`).

use core::fmt::Write as _;
use core::sync::atomic::{AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_net::raw::{IpProtocol, IpVersion, RawSocket};
use embassy_net::tcp::TcpSocket;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, with_timeout};
use embedded_io_async::Write;
use static_cell::StaticCell;
use ull_esp_board_esp32_cam::{Board, BoardError, Config, FrameSize, Power, Sensor, psram_buffer};
use ull_esp_platform::camera::Camera as Capture;
use ull_esp_platform::config::WifiConfig;
use ull_esp_platform::wifi::{StationNetworkConfig, WifiStackResources};
use ull_esp_platform::{settings, setup};

use crate::ESP_APP_DESC;

/// Concurrent HTTP connections: four viewers, a `/jpg` and a `/stats`.
const WORKERS: usize = 6;
/// Largest JPEG frame kept: a fifth of a byte per pixel at QXGA (2048 x
/// 1536). Three of these take 1.9 MB of the 4 MB PSRAM. Measured on a
/// detailed scene at q12: UXGA ~140 KB, QXGA over 256 KB.
const FRAME_BYTES: usize = 2048 * 1536 / 5;
/// Socket buffers, in PSRAM: smoltcp copies through them with the CPU, so
/// they need not be DMA-capable, and internal RAM is short.
const RX_BYTES: usize = 1024;
const TX_BYTES: usize = 32 * 1024;
/// Longest wait for a frame before a request gives up, so a stopped camera
/// cannot hold every worker.
const FRAME_WAIT: Duration = Duration::from_secs(2);
/// Longest silence from a client before its connection is dropped. Above
/// a few retransmissions: each doubles the wait (RFC 6298 §5.5), and once
/// one waits longer than this the client has nothing to answer, so a lossy
/// but live link was reset at 10 s.
const SILENCE: Duration = Duration::from_secs(30);
/// Longest wait for a client to close after the response.
const LINGER: Duration = Duration::from_secs(2);

type Shared<T> = Mutex<CriticalSectionRawMutex, T>;

/// The workers, the DHCP client and the raw socket.
static RESOURCES: WifiStackResources<{ WORKERS + 2 }> = WifiStackResources::new();
static CAPTURE: StaticCell<Capture> = StaticCell::new();
static SENSOR: StaticCell<Shared<(Sensor, Power, Config)>> = StaticCell::new();
/// Workers in `accept`, a bit each. smoltcp 0.13 gives a segment to the
/// first socket in slot order that accepts it, and a listener accepts any
/// SYN, so one below a socket in SYN-RECEIVED would take its client's
/// retransmitted SYN: two sockets for one connection, then a reset. The
/// sockets, made in worker order and kept, sit in worker order; a worker
/// listens again only while none above it is in `accept`.
static ACCEPTING: Watch<CriticalSectionRawMutex, u32, WORKERS> = Watch::new_with(0);
/// Frames written to HTTP clients.
static SENT: AtomicU32 = AtomicU32::new(0);

pub async fn run(spawner: Spawner) -> Result<(), BoardError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0);
    let mut board = ull_esp_board_esp32_cam::take_board!(peripherals);
    log::info!("esp32-cam-stream {}", ESP_APP_DESC.version());

    let mut flash = board.flash.into_storage()?;
    let (settings, source) = settings::load(&mut flash, ull_esp_platform::built_in_settings!());
    if let Some(reason) = setup::reason(source) {
        log::info!("setup mode: {reason}");
        board.red_led.set(true);
        match board
            .wifi
            .run_setup(spawner, flash, settings, ESP_APP_DESC.version())
            .await? {}
    }

    let config = Config::default();
    let camera = board.camera.start(&config, FRAME_BYTES).await?;
    log::info!(
        "camera: {} {:?} q{}",
        camera.sensor.name(),
        config.size,
        config.quality
    );
    let capture = CAPTURE.init(camera.capture);
    let sensor = SENSOR.init(Mutex::new((camera.sensor, camera.power, config)));

    let wifi_config = WifiConfig::new(settings.wifi_ssid.as_str(), settings.wifi_password.as_str());
    let wifi = board.wifi.into_station_with(
        spawner,
        &wifi_config,
        StationNetworkConfig::default(),
        &RESOURCES,
    )?;
    wifi.watch_for_setup(spawner)?;

    let stack = wifi.stack();
    // A raw TCP socket without buffers, kept for good: smoltcp then drops a
    // SYN no worker takes instead of resetting it, and the client retries
    // (RFC 6298 §2: after 1 s) instead of being refused.
    core::mem::forget(RawSocket::new(
        stack,
        Some(IpVersion::Ipv4),
        Some(IpProtocol::Tcp),
        &mut [],
        &mut [],
        &mut [],
        &mut [],
    ));
    for index in 0..WORKERS {
        let (rx, tx) = psram_buffer(RX_BYTES + TX_BYTES).split_at_mut(RX_BYTES);
        let socket = TcpSocket::new(stack, rx, tx);
        spawner.spawn(
            http_task(socket, index, capture, sensor).map_err(|_| BoardError::TaskSpawn("http"))?,
        );
    }
    stack.wait_config_up().await;
    if let Some(config) = stack.config_v4() {
        log::info!("http://{}/", config.address.address());
    }
    Ok(())
}

#[embassy_executor::task(pool_size = WORKERS)]
async fn http_task(
    mut socket: TcpSocket<'static>,
    index: usize,
    capture: &'static Capture,
    sensor: &'static Shared<(Sensor, Power, Config)>,
) {
    let mut accepting = ACCEPTING.receiver().expect("a receiver per worker");
    let toggle = || {
        ACCEPTING
            .sender()
            .send_modify(|m| *m = m.map(|m| m ^ 1 << index))
    };
    socket.set_timeout(Some(SILENCE));
    loop {
        accepting.get_and(|mask| mask >> index <= 1).await;
        toggle();
        let accepted = socket.accept(80).await;
        toggle();
        if accepted.is_ok() {
            if let Err(err) = serve(&mut socket, capture, sensor).await {
                log::debug!("http: {err:?}");
            }
            // Wait until the send ring and our FIN are acked (bounded by the
            // socket timeout), then for the client's FIN: the abort below
            // drops unsent data, and a reset that overtakes the response
            // makes the client drop what it has not read yet.
            socket.close();
            let _ = socket.flush().await;
            let _ = with_timeout(LINGER, async {
                let mut sink = [0; 64];
                while let Ok(1..) = socket.read(&mut sink).await {}
            })
            .await;
        }
        socket.abort();
    }
}

type Io = Result<(), embassy_net::tcp::Error>;

async fn serve(
    socket: &mut TcpSocket<'_>,
    capture: &Capture,
    sensor: &Shared<(Sensor, Power, Config)>,
) -> Io {
    let mut request = [0; 512];
    let mut len = 0;
    while !request[..len].windows(4).any(|w| w == b"\r\n\r\n") && len < request.len() {
        match socket.read(&mut request[len..]).await? {
            0 => return Ok(()),
            n => len += n,
        }
    }
    let line = request[..len]
        .split(|&b| b == b'\r')
        .next()
        .unwrap_or_default();
    let target = line.split(|&b| b == b' ').nth(1).unwrap_or_default();
    let (path, query) = match target.iter().position(|&b| b == b'?') {
        Some(i) => (&target[..i], &target[i + 1..]),
        None => (target, &b""[..]),
    };
    match path {
        b"/" => respond(socket, "text/html", INDEX.as_bytes()).await,
        b"/jpg" => {
            let Ok(frame) = with_timeout(FRAME_WAIT, capture.frame(None)).await else {
                return respond(socket, "text/plain", b"no frame\n").await;
            };
            respond(socket, "image/jpeg", &frame).await?;
            SENT.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        b"/stream" => stream(socket, capture).await,
        b"/blast" => {
            static BLOCK: [u8; 4096] = [0x55; 4096];
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n")
                .await?;
            let kib = query.strip_prefix(b"kib=").map_or(1024, number);
            for _ in 0..kib.div_ceil(4) {
                socket.write_all(&BLOCK).await?;
            }
            Ok(())
        }
        b"/stats" => {
            let stats = capture.stats();
            let rssi = ull_esp_platform::wifi::rssi_dbm();
            let sent = SENT.load(Ordering::Relaxed);
            let (stack, stack_size) = ull_esp_platform::runtime::main_stack_peak();
            let text = alloc::format!(
                "{stats:?}\nsent {sent}, rssi {rssi:?} dBm\nmain stack peak {stack} of {stack_size} B\n{}\n",
                esp_alloc::HEAP.stats()
            );
            respond(socket, "text/plain", text.as_bytes()).await
        }
        b"/set" => {
            let mut sensor = sensor.lock().await;
            let (sensor, power, config) = &mut *sensor;
            capture.stop();
            let mut on = true;
            for pair in query.split(|&b| b == b'&') {
                let result = match pair {
                    [b's', b'i', b'z', b'e', b'=', size @ ..] => match frame_size(size) {
                        Some(size) => {
                            config.size = size;
                            sensor.set_frame_size(size).await
                        }
                        None => Ok(()),
                    },
                    [b'q', b'=', q @ ..] => {
                        config.quality = number(q).min(63) as u8;
                        sensor.set_quality(config.quality).await
                    }
                    [b'c', b'a', b'm', b'e', b'r', b'a', b'=', state @ ..] => {
                        on = state != b"off";
                        power.set(on).await;
                        if on {
                            sensor.reinit(config).await
                        } else {
                            Ok(())
                        }
                    }
                    _ => Ok(()),
                };
                if let Err(err) = result {
                    log::warn!("set: {err}");
                }
            }
            if on {
                capture.start();
            }
            log::info!("set: {}", core::str::from_utf8(query).unwrap_or(""));
            respond(socket, "text/plain", b"ok\n").await
        }
        _ => respond(socket, "text/plain", b"not found\n").await,
    }
}

async fn stream(socket: &mut TcpSocket<'_>, capture: &Capture) -> Io {
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=frame\r\nCache-Control: no-store\r\n\r\n")
        .await?;
    let mut seen = None;
    loop {
        // Take the next frame only once the last one is out, so a frame that
        // fits the send ring is copied in at once and its buffer freed: a
        // slow viewer skips frames instead of holding the buffers the
        // capture and the other viewers need.
        socket.flush().await?;
        let Ok(frame) = with_timeout(FRAME_WAIT, capture.frame(seen)).await else {
            return Ok(());
        };
        seen = Some(frame.sequence);
        let mut head = heapless_text();
        let _ = write!(
            head,
            "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
            frame.len()
        );
        socket.write_all(head.as_bytes()).await?;
        // Straight from the PSRAM frame buffer into the socket's send ring:
        // the only copy on the way to the Wi-Fi driver.
        socket.write_all(&frame).await?;
        socket.write_all(b"\r\n").await?;
        drop(frame);
        SENT.fetch_add(1, Ordering::Relaxed);
    }
}

async fn respond(socket: &mut TcpSocket<'_>, content_type: &str, body: &[u8]) -> Io {
    let mut head = heapless_text();
    let _ = write!(
        head,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(body).await
}

/// Room for the longest response head, 114 bytes, kept in every worker's
/// future while it is written.
fn heapless_text() -> heapless::String<128> {
    heapless::String::new()
}

fn frame_size(name: &[u8]) -> Option<FrameSize> {
    FrameSize::ALL.into_iter().find(|size| {
        let mut text = heapless_text();
        let _ = write!(text, "{size:?}");
        text.as_bytes().eq_ignore_ascii_case(name)
    })
}

fn number(digits: &[u8]) -> u32 {
    digits
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0, |n: u32, b| {
            n.saturating_mul(10).saturating_add(u32::from(b - b'0'))
        })
}

const INDEX: &str = "<!doctype html><title>ESP32-CAM</title>\
<body style=margin:0;background:#000><img src=/stream style=width:100%>";
