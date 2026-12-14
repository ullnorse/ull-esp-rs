//! ESP32-CAM over HTTP: `/stream` is MJPEG, `/jpg` one JPEG, `/stats` the
//! capture and memory counters, `/set?size=vga&q=10` changes the frame size
//! and JPEG quality. Wi-Fi comes from the settings saved on the board, from
//! `~/.config/ull-esp/device.env`, or from setup mode (`ull-setup-xxxx`).

use core::fmt::Write as _;
use core::sync::atomic::{AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use embedded_io_async::Write;
use static_cell::StaticCell;
use ull_esp_board_esp32_cam::{Board, BoardError, Config, FrameSize, Sensor, psram_buffer};
use ull_esp_platform::camera::Camera as Capture;
use ull_esp_platform::config::WifiConfig;
use ull_esp_platform::wifi::{StationNetworkConfig, WifiStackResources};
use ull_esp_platform::{settings, setup};

use crate::ESP_APP_DESC;

/// Concurrent HTTP connections.
const WORKERS: usize = 3;
/// Largest JPEG frame kept; three of these live in PSRAM. UXGA at the
/// default quality stays well under it.
const FRAME_BYTES: usize = 256 * 1024;
/// Socket send buffer, in PSRAM: smoltcp copies out of it with the CPU, so
/// it need not be DMA-capable, and internal RAM is short.
const TX_BYTES: usize = 32 * 1024;

type Shared<T> = Mutex<CriticalSectionRawMutex, T>;

static RESOURCES: WifiStackResources<{ WORKERS + 1 }> = WifiStackResources::new();
static CAPTURE: StaticCell<Shared<Capture>> = StaticCell::new();
static SENSOR: StaticCell<Shared<Sensor>> = StaticCell::new();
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
    let capture = CAPTURE.init(Mutex::new(camera.capture));
    let sensor = SENSOR.init(Mutex::new(camera.sensor));

    let wifi_config = WifiConfig::new(settings.wifi_ssid.as_str(), settings.wifi_password.as_str());
    let wifi = board.wifi.into_station_with(
        spawner,
        &wifi_config,
        StationNetworkConfig::default(),
        &RESOURCES,
    )?;
    wifi.watch_for_setup(spawner)?;

    let stack = wifi.stack();
    for _ in 0..WORKERS {
        spawner
            .spawn(http_task(stack, capture, sensor).map_err(|_| BoardError::TaskSpawn("http"))?);
    }
    spawner.spawn(stats_task(stack, capture).map_err(|_| BoardError::TaskSpawn("stats"))?);
    Ok(())
}

#[embassy_executor::task]
async fn stats_task(stack: Stack<'static>, capture: &'static Shared<Capture>) {
    let (mut frames, mut sent, mut at, mut shown) = (0, 0, Instant::now(), false);
    loop {
        Timer::after(Duration::from_secs(5)).await;
        if let (false, Some(config)) = (shown, stack.config_v4()) {
            log::info!("http://{}/", config.address.address());
            shown = true;
        }
        let stats = capture.lock().await.stats();
        let now_sent = SENT.load(Ordering::Relaxed);
        let ms = (Instant::now() - at).as_millis().max(1) as u32;
        log::info!(
            "capture {} fps, sent {} fps, last {} B, replaced {}, overflow {}, chunks {}; {}",
            fps(stats.frames - frames, ms),
            fps(now_sent - sent, ms),
            stats.last_len,
            stats.replaced,
            stats.overflows,
            stats.chunks,
            esp_alloc::HEAP.stats()
        );
        (frames, sent, at) = (stats.frames, now_sent, Instant::now());
    }
}

/// Frames per second with one decimal, as `12.3`.
struct Fps(u32);

impl core::fmt::Display for Fps {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{}", self.0 / 10, self.0 % 10)
    }
}

fn fps(frames: u32, ms: u32) -> Fps {
    Fps(frames * 10_000 / ms)
}

#[embassy_executor::task(pool_size = WORKERS)]
async fn http_task(
    stack: Stack<'static>,
    capture: &'static Shared<Capture>,
    sensor: &'static Shared<Sensor>,
) {
    let mut rx = [0; 1024];
    let tx = psram_buffer(TX_BYTES);
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, tx);
        socket.set_timeout(Some(Duration::from_secs(10)));
        if socket.accept(80).await.is_ok() {
            if let Err(err) = serve(&mut socket, capture, sensor).await {
                log::debug!("http: {err:?}");
            }
            socket.close();
            let _ = socket.flush().await;
        }
        socket.abort();
    }
}

type Io = Result<(), embassy_net::tcp::Error>;

async fn serve(
    socket: &mut TcpSocket<'_>,
    capture: &Shared<Capture>,
    sensor: &Shared<Sensor>,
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
            let mut capture = capture.lock().await;
            let frame = capture.frame().await;
            respond(socket, "image/jpeg", &frame).await?;
            SENT.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        b"/stream" => stream(socket, capture).await,
        b"/stats" => {
            let stats = capture.lock().await.stats();
            let mut text = heapless_text();
            let _ = write!(text, "{stats:?}\n{}\n", esp_alloc::HEAP.stats());
            respond(socket, "text/plain", text.as_bytes()).await
        }
        b"/set" => {
            let mut sensor = sensor.lock().await;
            let mut capture = capture.lock().await;
            capture.stop();
            for pair in query.split(|&b| b == b'&') {
                let result = match pair {
                    [b's', b'i', b'z', b'e', b'=', size @ ..] => match frame_size(size) {
                        Some(size) => sensor.set_frame_size(size).await,
                        None => Ok(()),
                    },
                    [b'q', b'=', q @ ..] => sensor.set_quality(number(q)).await,
                    _ => Ok(()),
                };
                if let Err(err) = result {
                    log::warn!("set: {err}");
                }
            }
            capture.start();
            log::info!("set: {}", core::str::from_utf8(query).unwrap_or(""));
            respond(socket, "text/plain", b"ok\n").await
        }
        _ => respond(socket, "text/plain", b"not found\n").await,
    }
}

async fn stream(socket: &mut TcpSocket<'_>, capture: &Shared<Capture>) -> Io {
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=frame\r\nCache-Control: no-store\r\n\r\n")
        .await?;
    loop {
        let mut capture = capture.lock().await;
        let frame = capture.frame().await;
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
        drop(capture);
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

fn heapless_text() -> heapless::String<512> {
    heapless::String::new()
}

fn frame_size(name: &[u8]) -> Option<FrameSize> {
    FrameSize::ALL.into_iter().find(|size| {
        let mut text = heapless_text();
        let _ = write!(text, "{size:?}");
        text.as_bytes().eq_ignore_ascii_case(name)
    })
}

fn number(digits: &[u8]) -> u8 {
    digits
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0u8, |n, b| n.saturating_mul(10).saturating_add(b - b'0'))
}

const INDEX: &str = "<!doctype html><title>ESP32-CAM</title>\
<body style=margin:0;background:#000><img src=/stream style=width:100%>";
