use std::time::{Duration, Instant};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::http::client::{
    Configuration as ClientHttpConfiguration, EspHttpConnection, FollowRedirectsPolicy,
};
use esp_idf_svc::http::server::{Configuration as HttpConfiguration, EspHttpServer, Method};
use esp_idf_svc::io::Write;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::{EspSntp, SyncStatus};
use esp_idf_svc::sys::{
    EspError, MALLOC_CAP_8BIT, MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM, esp_crt_bundle_attach,
    heap_caps_get_free_size, heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size,
    heap_caps_monitor_local_minimum_free_size_start,
    heap_caps_monitor_local_minimum_free_size_stop, settimeofday, timeval,
};
use esp_idf_svc::wifi::{BlockingWifi, ClientConfiguration, Configuration, EspWifi, WifiEvent};

#[cfg(feature = "signature-test")]
mod signatures;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    log_heap("Boot");
    log::info!("Hello, world!");

    #[cfg(feature = "signature-test")]
    signatures::run()?;

    let (Some(ssid), Some(password)) = (option_env!("WIFI_SSID"), option_env!("WIFI_PASSWORD"))
    else {
        log::info!("Set WIFI_SSID and WIFI_PASSWORD at build time to run the Wi-Fi test");
        return Ok(());
    };
    let configuration = Configuration::Client(ClientConfiguration {
        ssid: ssid.try_into().map_err(|_| "WIFI_SSID exceeds 32 bytes")?,
        password: password
            .try_into()
            .map_err(|_| "WIFI_PASSWORD exceeds 64 bytes")?,
        ..Default::default()
    });

    let peripherals = Peripherals::take()?;
    let event_loop = EspSystemEventLoop::take()?;
    let _wifi_events = event_loop.subscribe::<WifiEvent, _>(|event| {
        if let WifiEvent::StaDisconnected(event) = event {
            log::warn!("Wi-Fi disconnect reason {}", event.reason());
        }
    })?;
    let _nvs = EspDefaultNvsPartition::take()?;
    // Keep the test credentials out of Wi-Fi's NVS storage.
    let wifi = EspWifi::new(peripherals.modem, event_loop.clone(), None)?;
    let mut wifi = BlockingWifi::wrap(wifi, event_loop)?;
    wifi.set_configuration(&configuration)?;
    wifi.start()?;
    log::info!("Connecting to Wi-Fi");
    if let Err(error) = wifi.connect() {
        if let Err(error) = wifi.disconnect() {
            log::warn!("Could not stop the Wi-Fi connection attempt: {error}");
        }
        match wifi.scan() {
            Ok(access_points) => {
                if let Some(ap) = access_points.iter().find(|ap| ap.ssid.as_str() == ssid) {
                    log::info!(
                        "Configured network found on channel {} with signal {} dBm and authentication {:?}",
                        ap.channel,
                        ap.signal_strength,
                        ap.auth_method
                    );
                } else {
                    log::warn!(
                        "Configured network not found among {} visible access points",
                        access_points.len()
                    );
                    if let Some((prefix, _)) = ssid.split_once('_') {
                        let prefix = prefix.to_ascii_lowercase();
                        for ap in &access_points {
                            if ap.ssid.as_str().to_ascii_lowercase().starts_with(&prefix) {
                                log::info!(
                                    "Similar network: {:?}, channel {}",
                                    ap.ssid,
                                    ap.channel
                                );
                            }
                        }
                    }
                }
            }
            Err(error) => log::warn!("Wi-Fi scan failed: {error}"),
        }
        return Err(error.into());
    }
    log::info!("Wi-Fi associated, waiting for an IP address");
    wifi.wait_netif_up()?;

    let ip = wifi.wifi().sta_netif().get_ip_info()?.ip;
    log::info!("Wi-Fi connected, IP address {ip}");
    log_heap("After Wi-Fi");

    let mut http_server = EspHttpServer::new(&HttpConfiguration::default())?;
    http_server.fn_handler("/", Method::Get, |request| {
        request
            .into_response(200, None, &[("Content-Type", "text/html; charset=utf-8")])?
            .write_all(b"<!doctype html><html lang=\"en\"><title>Hello, world!</title><p>Hello, world!</p></html>")
    })?;
    log::info!("Serving Hello, world! at http://{ip}/");
    log_heap("After HTTP startup");

    if let Err(error) = run_https_test() {
        log::error!("Outbound HTTPS test failed: {error}");
    }

    log_heap("Before LAN HTTP request");
    if let Err(error) = measure_heap_minimum("LAN HTTP", || {
        log::info!("LAN HTTP heap test ready at http://{ip}/ for 10 seconds");
        std::thread::sleep(Duration::from_secs(10));
    }) {
        log::error!("LAN HTTP heap test failed: {error}");
    }

    loop {
        std::thread::park();
    }
}

fn run_https_test() -> Result<(), Box<dyn std::error::Error>> {
    set_test_clock()?;

    let url = "https://example.com/";
    log::info!("Sending GET {url}");
    let (status, bytes) = measure_heap_minimum("HTTPS", || https_get(url))??;
    log::info!("GET {url} returned HTTP {status}, {bytes} body bytes");
    Ok(())
}

fn measure_heap_minimum<T>(phase: &str, operation: impl FnOnce() -> T) -> Result<T, EspError> {
    // SAFETY: The board test runs the two monitoring windows sequentially on the main task.
    EspError::convert(unsafe { heap_caps_monitor_local_minimum_free_size_start() })?;
    let result = operation();
    // SAFETY: These queries only take capability masks. The monitor must still be running.
    let (internal_min, psram_min) = unsafe {
        (
            heap_caps_get_minimum_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
            heap_caps_get_minimum_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT),
        )
    };
    // SAFETY: This test started the monitoring window above.
    EspError::convert(unsafe { heap_caps_monitor_local_minimum_free_size_stop() })?;
    log::info!("{phase} minimum free heap: {internal_min} internal bytes, {psram_min} PSRAM bytes");
    Ok(result)
}

fn set_test_clock() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(seconds) = option_env!("TEST_UNIX_TIME") {
        let time = timeval {
            tv_sec: seconds.parse()?,
            tv_usec: 0,
        };
        // SAFETY: The timeval is valid for this call and the obsolete timezone argument is null.
        if unsafe { settimeofday(&time, std::ptr::null()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        log::info!("Using the host build time for TLS certificate validation");
        return Ok(());
    }

    let sntp = EspSntp::new_default()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while sntp.get_sync_status() != SyncStatus::Completed {
        if Instant::now() >= deadline {
            return Err("Clock synchronization timed out".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    log::info!("Clock synchronized for TLS certificate validation");
    Ok(())
}

fn https_get(url: &str) -> Result<(u16, usize), EspError> {
    let mut connection = EspHttpConnection::new(&ClientHttpConfiguration {
        timeout: Some(Duration::from_secs(10)),
        follow_redirects_policy: FollowRedirectsPolicy::FollowNone,
        crt_bundle_attach: Some(esp_crt_bundle_attach),
        ..Default::default()
    })?;
    connection.initiate_request(Method::Get, url, &[])?;
    connection.initiate_response()?;

    let status = connection.status();
    let mut bytes = 0;
    let mut buffer = [0; 512];
    loop {
        let count = connection.read(&mut buffer)?;
        if count == 0 {
            return Ok((status, bytes));
        }
        bytes += count;
    }
}

fn log_heap(phase: &str) {
    let internal_ram = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    let psram = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;
    // SAFETY: Both queries accept a capability mask and are thread-safe.
    let (internal_free, internal_largest, psram_free, psram_largest) = unsafe {
        (
            heap_caps_get_free_size(internal_ram),
            heap_caps_get_largest_free_block(internal_ram),
            heap_caps_get_free_size(psram),
            heap_caps_get_largest_free_block(psram),
        )
    };

    log::info!(
        "{phase} internal RAM: {internal_free} bytes free, {internal_largest} bytes in the largest free block"
    );
    log::info!(
        "{phase} PSRAM: {psram_free} bytes free, {psram_largest} bytes in the largest free block"
    );
}
