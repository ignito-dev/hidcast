//! Debug: list every BLE advertiser seen (no filter) for N seconds.
use btleplug::api::{Central, Manager as _, Peripheral as _, ScanFilter};
use btleplug::platform::Manager;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(6);
    let adapter = Manager::new().await?.adapters().await?.into_iter().next().ok_or("no adapter")?;
    adapter.start_scan(ScanFilter::default()).await?;
    tokio::time::sleep(Duration::from_secs(secs)).await;
    for p in adapter.peripherals().await? {
        if let Some(pr) = p.properties().await? {
            let svc: Vec<String> = pr.services.iter().map(|u| u.to_string()).collect();
            let mfg: Vec<String> = pr.manufacturer_data.iter().map(|(k, v)| format!("{k:04x}:{}", v.iter().map(|b| format!("{b:02x}")).collect::<String>())).collect();
            println!("{:?} rssi={:?} name={:?} svc={:?} mfg={:?}", p.id(), pr.rssi, pr.local_name, svc, mfg);
        }
    }
    Ok(())
}
