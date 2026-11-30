//! btleplug implementation: scanning, tag matching and the BLE [`Transport`].
//!
//! Receivers are identified by their advertisement tag (HMAC over a rotating
//! salt with the PSK, see [`hidcast_proto::adv`]), never by MAC address:
//! macOS hides addresses and the firmware may use a random one.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use btleplug::api::{Central, CentralEvent, CentralState, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType};
use btleplug::platform::{Adapter, Manager, Peripheral, PeripheralId};
use futures::StreamExt;
use futures::future::BoxFuture;
use hidcast_proto::adv::{self, COMPANY_ID, MFG_DATA_LEN, RX_CHAR_UUID, SERVICE_UUID, TX_CHAR_UUID};
use hidcast_proto::crypto::Psk;
use hidcast_proto::frame::MIN_ATT_MTU;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};
use uuid::Uuid;

use crate::caching::{CachingConnector, Peripherals};
use crate::transport::{Connection, Transport};
use crate::{LinkError, Result};

pub const SERVICE: Uuid = Uuid::from_u128(SERVICE_UUID);
pub const TX_CHAR: Uuid = Uuid::from_u128(TX_CHAR_UUID);
pub const RX_CHAR: Uuid = Uuid::from_u128(RX_CHAR_UUID);

/// What a scanned HIDCast receiver turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FoundKind {
    /// Its tag matches the PSK of this known receiver.
    Known { dev_id: u64 },
    /// Advertises the "no key" marker (zero salt and tag).
    Unprovisioned,
    /// A HIDCast receiver whose key we don't hold (or that speaks another
    /// protocol version, or whose manufacturer data hasn't arrived yet).
    Unknown { proto: Option<u8> },
}

#[derive(Clone, Debug)]
pub struct Found {
    pub kind: FoundKind,
    pub rssi: Option<i16>,
    pub local_name: Option<String>,
    /// Platform peripheral handle (pass to
    /// [`BleConnector::with_peripheral`](CachingConnector::with_peripheral)).
    pub id: PeripheralId,
}

/// The first Bluetooth adapter.
pub async fn adapter() -> Result<Adapter> {
    let manager = Manager::new().await?;
    let a = manager.adapters().await?.into_iter().next().ok_or(LinkError::NoAdapter)?;
    match a.adapter_state().await {
        Ok(CentralState::PoweredOff) => return Err(LinkError::Ble("Bluetooth is turned off".into())),
        Ok(s) => log::debug!("adapter state {s:?}"),
        Err(e) => log::debug!("adapter state unavailable: {e}"),
    }
    Ok(a)
}

/// Classify one advertisement's HIDCast manufacturer data.
pub fn classify(mfg: Option<&[u8]>, known: &[(u64, Psk)]) -> FoundKind {
    let Some(d) = mfg else { return FoundKind::Unknown { proto: None } };
    if let Some((id, _)) = known.iter().find(|(_, psk)| adv::matches(psk, d)) {
        return FoundKind::Known { dev_id: *id };
    }
    if d.len() >= MFG_DATA_LEN && d[0] == hidcast_proto::PROTO_VERSION && d[1..MFG_DATA_LEN].iter().all(|&b| b == 0) {
        return FoundKind::Unprovisioned;
    }
    FoundKind::Unknown { proto: d.first().copied() }
}

/// Scan for HIDCast receivers for `timeout`, matching each against the
/// `known` (dev_id, PSK) pairs.
pub async fn scan(known: &[(u64, Psk)], timeout: Duration) -> Result<Vec<Found>> {
    let a = adapter().await?;
    scan_with(&a, known, timeout, None).await
}

/// With `stop_on`: keep listening this long after the first match, so every
/// peripheral claiming to be that receiver is seen and the strongest one can
/// be picked (advertising interval is 100–150 ms).
const STOP_SETTLE: Duration = Duration::from_millis(600);

/// What an adapter event says about a peripheral during a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sighting {
    /// It carries what an advertisement just delivered (manufacturer data,
    /// signal strength, updated properties).
    Advertisement,
    /// It only names the peripheral. BlueZ sends these for every device it
    /// remembers as soon as the event stream opens, heard or not.
    Listing,
}

fn sighting(ev: &CentralEvent) -> Option<(&PeripheralId, Sighting)> {
    match ev {
        CentralEvent::ManufacturerDataAdvertisement { id, .. }
        | CentralEvent::RssiUpdate { id, .. }
        | CentralEvent::DeviceUpdated(id) => Some((id, Sighting::Advertisement)),
        CentralEvent::DeviceDiscovered(id) | CentralEvent::ServicesAdvertisement { id, .. } => {
            Some((id, Sighting::Listing))
        }
        _ => None,
    }
}

/// Which peripherals a scan actually heard from, as opposed to the ones the
/// OS only remembers from earlier scans.
///
/// The difference matters because the receiver changes its address: the OS
/// keeps the entry for the old one, with manufacturer data that still
/// matches the key, long after nothing answers there.
struct Heard<I> {
    /// Known to the OS before the scan started.
    remembered: HashSet<I>,
    live: HashSet<I>,
}

impl<I: Clone + Eq + Hash> Heard<I> {
    fn new(remembered: HashSet<I>) -> Self {
        Self { remembered, live: HashSet::new() }
    }

    fn note(&mut self, id: &I, s: Sighting) {
        // A listing proves something only for a peripheral the OS didn't
        // know: that one was created by an advertisement of this scan.
        if s == Sighting::Advertisement || !self.remembered.contains(id) {
            self.live.insert(id.clone());
        }
    }

    fn is_live(&self, id: &I) -> bool {
        self.live.contains(id)
    }
}

/// Like [`scan`] on a given adapter; with `stop_on`, returns shortly
/// ([`STOP_SETTLE`]) after an advertisement of that receiver is first heard.
/// An entry the OS merely remembers doesn't end the scan early: it may be
/// the receiver's previous address, and stopping there would leave the
/// current one unheard.
///
/// Sorted best first: peripherals heard during this scan before ones only
/// known from the OS cache, then by RSSI (strongest first).
pub async fn scan_with(
    adapter: &Adapter,
    known: &[(u64, Psk)],
    timeout: Duration,
    stop_on: Option<u64>,
) -> Result<Vec<Found>> {
    let mut events = adapter.events().await?;
    let mut found: HashMap<PeripheralId, Found> = HashMap::new();
    // Peripherals the OS already knows about from earlier scans, taken
    // before this one starts so that none of them is here because of it.
    let mut remembered = HashSet::new();
    if let Ok(ps) = adapter.peripherals().await {
        for p in ps {
            remembered.insert(p.id());
            consider(&p, known, &mut found).await;
        }
    }
    let mut heard = Heard::new(remembered);

    adapter.start_scan(ScanFilter { services: vec![SERVICE] }).await?;
    let deadline = Instant::now() + timeout;
    let seen_target = |found: &HashMap<PeripheralId, Found>, heard: &Heard<PeripheralId>| {
        stop_on.is_some_and(|want| {
            found.values().any(|f| f.kind == FoundKind::Known { dev_id: want } && heard.is_live(&f.id))
        })
    };
    let mut stop_at = deadline;
    loop {
        tokio::select! {
            ev = events.next() => {
                let Some(ev) = ev else { break };
                let Some((id, s)) = sighting(&ev) else { continue };
                if let Ok(p) = adapter.peripheral(id).await {
                    heard.note(id, s);
                    consider(&p, known, &mut found).await;
                    if stop_at == deadline && seen_target(&found, &heard) {
                        stop_at = deadline.min(Instant::now() + STOP_SETTLE);
                    }
                }
            }
            _ = sleep_until(stop_at) => break,
        }
    }
    if let Err(e) = adapter.stop_scan().await {
        log::debug!("stop_scan: {e}");
    }
    let mut v: Vec<Found> = found.into_values().collect();
    v.sort_by_key(|f| std::cmp::Reverse((heard.is_live(&f.id), f.rssi.unwrap_or(i16::MIN))));
    Ok(v)
}

/// One advertiser as the OS reports it (diagnostics: `hidcast scan --all`).
#[derive(Debug, Clone)]
pub struct RawAdvertiser {
    pub address: String,
    pub name: Option<String>,
    pub rssi: Option<i16>,
    pub services: Vec<uuid::Uuid>,
    /// (company id, data length).
    pub manufacturer: Vec<(u16, usize)>,
    /// Advertises the HIDCast service UUID.
    pub hidcast_service: bool,
    /// Carries manufacturer data under the HIDCast company ID.
    pub hidcast_mfg: bool,
}

/// Scan with no filter at all and report every advertiser the OS delivers.
/// For diagnosing platforms where HIDCast receivers aren't found.
pub async fn scan_raw(timeout: Duration) -> Result<Vec<RawAdvertiser>> {
    let adapter = adapter().await?;
    adapter.start_scan(ScanFilter::default()).await?;
    sleep(timeout).await;
    let _ = adapter.stop_scan().await;
    let mut out = Vec::new();
    for p in adapter.peripherals().await? {
        let Ok(Some(pr)) = p.properties().await else { continue };
        out.push(RawAdvertiser {
            address: pr.address.to_string(),
            name: pr.local_name.clone(),
            rssi: pr.rssi,
            hidcast_service: pr.services.contains(&SERVICE),
            hidcast_mfg: pr.manufacturer_data.contains_key(&COMPANY_ID),
            services: pr.services.clone(),
            manufacturer: pr.manufacturer_data.iter().map(|(k, v)| (*k, v.len())).collect(),
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse((a.hidcast_service || a.hidcast_mfg, a.rssi.unwrap_or(i16::MIN))));
    Ok(out)
}

async fn consider(p: &Peripheral, known: &[(u64, Psk)], found: &mut HashMap<PeripheralId, Found>) {
    let Ok(Some(props)) = p.properties().await else { return };
    // The OS filter isn't honoured everywhere: check ourselves.
    if !props.services.contains(&SERVICE) {
        return;
    }
    let kind = classify(props.manufacturer_data.get(&COMPANY_ID).map(Vec::as_slice), known);
    let id = p.id();
    let entry = found.entry(id.clone()).or_insert_with(|| Found {
        kind: kind.clone(),
        rssi: props.rssi,
        local_name: props.local_name.clone(),
        id,
    });
    // Never downgrade a positive match (a later packet may lack mfg data).
    if !matches!(entry.kind, FoundKind::Known { .. }) {
        entry.kind = kind;
    }
    if props.rssi.is_some() {
        entry.rssi = props.rssi;
    }
    if props.local_name.is_some() {
        entry.local_name = props.local_name;
    }
}

// --------------------------------------------------------------- connector ---

/// Connects to one known receiver over btleplug, rescanning for it whenever
/// needed. [`CachingConnector`] describes when that is.
pub type BleConnector = CachingConnector<BleCentral>;

impl CachingConnector<BleCentral> {
    pub async fn new(dev_id: u64, psk: Psk) -> Result<Self> {
        Ok(Self::with_adapter(adapter().await?, dev_id, psk))
    }

    pub fn with_adapter(adapter: Adapter, dev_id: u64, psk: Psk) -> Self {
        Self::over(BleCentral { adapter, dev_id, psk, scan_timeout: Duration::from_secs(10) })
    }
}

/// How long [`BleCentral`] waits for the stack to confirm that an attempt
/// was taken back. A disconnect of a peripheral that was neither connected
/// nor connecting is not answered everywhere.
const ABANDON_TIMEOUT: Duration = Duration::from_secs(2);

/// The btleplug side of [`BleConnector`]: scans for one receiver's
/// advertisement tag and opens the GATT link to a peripheral.
pub struct BleCentral {
    adapter: Adapter,
    dev_id: u64,
    psk: Psk,
    /// How long a scan for the receiver lasts at most (default 10 s). It
    /// ends sooner once the receiver is heard.
    pub scan_timeout: Duration,
}

#[async_trait]
impl Peripherals for BleCentral {
    type Id = PeripheralId;

    async fn scan(&mut self) -> Result<Vec<PeripheralId>> {
        let found = scan_with(&self.adapter, &[(self.dev_id, self.psk)], self.scan_timeout, Some(self.dev_id)).await?;
        let want = FoundKind::Known { dev_id: self.dev_id };
        Ok(found.into_iter().filter(|f| f.kind == want).map(|f| f.id).collect())
    }

    async fn knows(&mut self, id: &PeripheralId) -> bool {
        self.adapter.peripheral(id).await.is_ok()
    }

    async fn open(&mut self, id: &PeripheralId) -> Result<Connection> {
        let p = self.adapter.peripheral(id).await?;
        if !p.is_connected().await.unwrap_or(false) {
            p.connect().await?;
        }
        p.discover_services().await?;
        let chars = p.characteristics();
        let find = |u: Uuid| -> Result<Characteristic> {
            chars
                .iter()
                .find(|c| c.uuid == u && c.service_uuid == SERVICE)
                .cloned()
                .ok_or_else(|| LinkError::MissingCharacteristic(u.to_string()))
        };
        let tx = find(TX_CHAR)?;
        let rx = find(RX_CHAR)?;
        let mtu = p.mtu();
        if mtu < MIN_ATT_MTU {
            log::warn!("ATT MTU is {mtu}, below the {MIN_ATT_MTU} HIDCast needs; frames may be truncated");
        }
        // Get the stream before subscribing so no early notification is lost.
        let mut notes = p.notifications().await?;
        p.subscribe(&rx).await?;
        let mut central = self.adapter.events().await?;

        let (ntx, mut nrx) = mpsc::unbounded_channel::<Vec<u8>>();
        let closed = Arc::new(AtomicBool::new(false));
        let pid = p.id();
        let flag = closed.clone();
        // Forward RX notifications; end the stream when the OS reports the
        // disconnect (btleplug's notification stream doesn't end everywhere).
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    n = notes.next() => match n {
                        Some(n) if n.uuid == RX_CHAR => {
                            if ntx.send(n.value).is_err() { break; }
                        }
                        Some(_) => {}
                        None => break,
                    },
                    e = central.next() => match e {
                        Some(CentralEvent::DeviceDisconnected(id)) if id == pid => break,
                        Some(_) => {}
                        None => break,
                    },
                    _ = ntx.closed() => break,
                }
                if flag.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        let notifications = Box::pin(futures::stream::poll_fn(move |cx| nrx.poll_recv(cx)));
        Ok(Connection { transport: Arc::new(BleTransport { p, tx, rx, closed }), notifications })
    }

    fn abandon(&mut self, id: &PeripheralId) -> BoxFuture<'static, ()> {
        let (adapter, id) = (self.adapter.clone(), id.clone());
        Box::pin(async move {
            // Dropping btleplug's connect future cancels nothing in the OS:
            // CoreBluetooth keeps a connect pending without limit, BlueZ
            // for as long as its own timeout. Disconnecting is what cancels
            // it, and what closes a connection that got further.
            let Ok(p) = adapter.peripheral(&id).await else { return };
            match tokio::time::timeout(ABANDON_TIMEOUT, p.disconnect()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log::debug!("giving up a connect attempt: {e}"),
                Err(_) => log::debug!("giving up a connect attempt: the disconnect was not confirmed"),
            }
        })
    }
}

struct BleTransport {
    p: Peripheral,
    tx: Characteristic,
    rx: Characteristic,
    closed: Arc<AtomicBool>,
}

#[async_trait]
impl Transport for BleTransport {
    async fn send(&self, frame: &[u8]) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(LinkError::Closed);
        }
        Ok(self.p.write(&self.tx, frame, WriteType::WithoutResponse).await?)
    }

    async fn disconnect(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.p.unsubscribe(&self.rx).await;
            if let Err(e) = self.p.disconnect().await {
                log::debug!("disconnect: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_adv() {
        let psk = [7u8; 32];
        let d = adv::encode_mfg_data(&psk, &[1, 2, 3, 4]);
        assert_eq!(classify(Some(&d), &[(9, [1; 32]), (5, psk)]), FoundKind::Known { dev_id: 5 });
        assert_eq!(classify(Some(&d), &[(9, [1; 32])]), FoundKind::Unknown { proto: Some(1) });
        assert_eq!(classify(Some(&adv::encode_unprovisioned_mfg_data()), &[(5, psk)]), FoundKind::Unprovisioned);
        assert_eq!(classify(None, &[]), FoundKind::Unknown { proto: None });
    }

    /// A receiver that restarted advertises under a new address; the OS
    /// still lists the old one. Only what this scan heard may end it early.
    #[test]
    fn remembered_peripherals_are_not_live_until_heard() {
        const OLD: u32 = 1;
        const NEW: u32 = 2;
        let mut h = Heard::new(HashSet::from([OLD]));
        // BlueZ replays what it remembers when the event stream opens.
        h.note(&OLD, Sighting::Listing);
        assert!(!h.is_live(&OLD));
        // A peripheral the OS didn't know was created by this scan.
        h.note(&NEW, Sighting::Listing);
        assert!(h.is_live(&NEW));
        // The old address is heard after all (the receiver didn't restart).
        h.note(&OLD, Sighting::Advertisement);
        assert!(h.is_live(&OLD));
    }

    #[test]
    fn uuids_match_proto() {
        assert_eq!(SERVICE.to_string(), "5ea37ca7-42f4-463a-b4bd-61ea41930cce");
    }
}
