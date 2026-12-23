//! Standalone MCC100 motion card simulator CLI and library runner with JSONL capture
//! and `capture_sim.py` drop-in parity capture support for Wine `MainApp.exe` parity runs.

use anyhow::{Context, Result, bail};
use clap::Parser;
use rslaser_controller::{
    CaptureCallback, CaptureFrame, CardSimulator, CardSimulatorConfig, DupFifoModel,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default UDP peripheral sink ports matching `parity/compare/capture_sim.py`.
pub const DEFAULT_SINK_UDP_PORTS: &str = "999,888,666";
/// Default TCP peripheral sink ports matching `parity/compare/capture_sim.py`.
pub const DEFAULT_SINK_TCP_PORTS: &str = "10001,9001";
/// Default UDP JSON control port.
pub const DEFAULT_CONTROL_PORT: u16 = 5020;

#[derive(Debug, Clone, Parser)]
#[command(name = "rslaser-cardsim", about = "MCC100 motion card simulator")]
pub struct CardSimArgs {
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long, default_value_t = 5020)]
    pub port: u16,
    #[arg(long)]
    pub tcp: bool,
    #[arg(long)]
    pub pessimistic: bool,
    #[arg(long, default_value = "accept-twice")]
    pub duplicate_fifo: String,
    #[arg(long)]
    pub capture_jsonl: Option<PathBuf>,
    #[arg(long)]
    pub homed: bool,
    #[arg(long)]
    pub onboard_zf: bool,
    /// Enable `capture_sim.py` drop-in parity capture directory (`card_frames.jsonl`, sink JSONLs, control UDP).
    #[arg(long)]
    pub parity_capture_dir: Option<PathBuf>,
    /// UDP JSON control port (used when `--parity-capture-dir` is set; supports `{"op":"idle"}` and `{"op":"state"}`).
    #[arg(long, default_value_t = DEFAULT_CONTROL_PORT)]
    pub control_port: u16,
    /// Comma-separated UDP sink ports to log and discard (empty string disables UDP sinks).
    #[arg(long, default_value = DEFAULT_SINK_UDP_PORTS)]
    pub sink_udp_ports: String,
    /// Comma-separated TCP sink ports to log and discard (empty string disables TCP sinks).
    #[arg(long, default_value = DEFAULT_SINK_TCP_PORTS)]
    pub sink_tcp_ports: String,
}

impl Default for CardSimArgs {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: DEFAULT_CONTROL_PORT,
            tcp: false,
            pessimistic: false,
            duplicate_fifo: "accept-twice".to_string(),
            capture_jsonl: None,
            homed: false,
            onboard_zf: false,
            parity_capture_dir: None,
            control_port: DEFAULT_CONTROL_PORT,
            sink_udp_ports: DEFAULT_SINK_UDP_PORTS.to_string(),
            sink_tcp_ports: DEFAULT_SINK_TCP_PORTS.to_string(),
        }
    }
}

impl CardSimArgs {
    pub fn to_sim_config(&self) -> Result<CardSimulatorConfig> {
        let dup = DupFifoModel::parse(&self.duplicate_fifo).map_err(anyhow::Error::msg)?;
        Ok(CardSimulatorConfig {
            host: self.host.clone(),
            port: self.port,
            transport: if self.tcp { "tcp" } else { "udp" }.to_string(),
            pessimistic: self.pessimistic,
            duplicate_fifo: dup,
            homed: self.homed,
            onboard_zf: self.onboard_zf,
            ..CardSimulatorConfig::default()
        })
    }

    pub fn parsed_sink_udp_ports(&self) -> Result<Vec<u16>> {
        parse_port_list(&self.sink_udp_ports)
    }

    pub fn parsed_sink_tcp_ports(&self) -> Result<Vec<u16>> {
        parse_port_list(&self.sink_tcp_ports)
    }
}

/// Parse a comma-separated list of ports; empty/whitespace-only returns an empty list.
pub fn parse_port_list(spec: &str) -> Result<Vec<u16>> {
    let mut ports = Vec::new();
    for raw in spec.split(',') {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let port: u16 = s
            .parse()
            .with_context(|| format!("invalid port '{s}' in port list '{spec}'"))?;
        ports.push(port);
    }
    Ok(ports)
}

fn udp_sink_name(port: u16) -> String {
    match port {
        999 => "onbzf".to_string(),
        888 => "udp888".to_string(),
        666 => "udp666".to_string(),
        other => format!("udp{other}"),
    }
}

fn tcp_sink_name(port: u16) -> String {
    match port {
        10001 => "laser_tcp".to_string(),
        9001 => "monitor_tcp".to_string(),
        other => format!("tcp{other}"),
    }
}

fn unix_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0F) as usize] as char);
    }
    out
}

/// Append-only synchronized JSONL writer matching `capture_sim.py`'s `<outdir>/<name>.jsonl` logs.
struct ParityLogWriter {
    outdir: PathBuf,
    files: Mutex<BTreeMap<String, std::fs::File>>,
    pending_rx: Mutex<Option<(f64, String)>>,
}

impl ParityLogWriter {
    fn new(outdir: &Path) -> Result<Self> {
        std::fs::create_dir_all(outdir)
            .with_context(|| format!("failed to create parity capture dir {}", outdir.display()))?;
        Ok(Self {
            outdir: outdir.to_path_buf(),
            files: Mutex::new(BTreeMap::new()),
            pending_rx: Mutex::new(None),
        })
    }

    fn append(&self, name: &str, mut rec: Value) {
        if let Some(obj) = rec.as_object_mut()
            && !obj.contains_key("t")
        {
            obj.insert("t".to_string(), json!(unix_ts()));
        }
        let Ok(line) = serde_json::to_string(&rec) else {
            return;
        };
        let Ok(mut map) = self.files.lock() else {
            return;
        };
        let file = match map.entry(name.to_string()) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let path = self.outdir.join(format!("{name}.jsonl"));
                let Ok(f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                else {
                    return;
                };
                e.insert(f)
            }
        };
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }

    fn record_card_frame(&self, frame: &CaptureFrame) {
        if frame.dir == "rx" {
            let prev = {
                let Ok(mut pending) = self.pending_rx.lock() else {
                    return;
                };
                pending.replace((frame.ts, frame.hex.clone()))
            };
            if let Some((t_prev, rx_prev)) = prev {
                self.append(
                    "card_frames",
                    json!({ "rx": rx_prev, "tx": Value::Null, "t": t_prev }),
                );
            }
        } else if frame.dir == "tx" {
            let prev = {
                let Ok(mut pending) = self.pending_rx.lock() else {
                    return;
                };
                pending.take()
            };
            if let Some((_, rx)) = prev {
                self.append(
                    "card_frames",
                    json!({ "rx": rx, "tx": frame.hex, "t": frame.ts }),
                );
            }
        }
    }

    fn flush_pending(&self) {
        let prev = self.pending_rx.lock().ok().and_then(|mut p| p.take());
        if let Some((t_prev, rx_prev)) = prev {
            self.append(
                "card_frames",
                json!({ "rx": rx_prev, "tx": Value::Null, "t": t_prev }),
            );
        }
    }
}

/// Running `rslaser-cardsim` instance together with optional parity sink/control listeners.
pub struct CardSimService {
    pub sim: Arc<CardSimulator>,
    pub card_port: u16,
    pub control_port: Option<u16>,
    pub udp_sink_ports: Vec<(String, u16)>,
    pub tcp_sink_ports: Vec<(String, u16)>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    logger: Option<Arc<ParityLogWriter>>,
    stopped: AtomicBool,
}

impl CardSimService {
    /// Stop all listeners, join worker threads, stop the simulator, and flush pending logs.
    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        let handles: Vec<JoinHandle<()>> = self
            .threads
            .lock()
            .map(|mut t| t.drain(..).collect())
            .unwrap_or_default();
        for h in handles {
            let _ = h.join();
        }
        self.sim.stop();
        if let Some(logger) = &self.logger {
            logger.flush_pending();
        }
    }
}

impl Drop for CardSimService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_udp_sink(
    host: &str,
    port: u16,
    logger: Arc<ParityLogWriter>,
    stop: Arc<AtomicBool>,
) -> Result<(String, u16, JoinHandle<()>)> {
    let sock = UdpSocket::bind((host, port))
        .with_context(|| format!("failed to bind UDP sink {host}:{port}"))?;
    let actual_port = sock.local_addr()?.port();
    let name = udp_sink_name(if port == 0 { actual_port } else { port });
    sock.set_read_timeout(Some(Duration::from_millis(50)))?;
    let log_name = name.clone();
    let handle = std::thread::Builder::new()
        .name(format!("cardsim-udp-{actual_port}"))
        .spawn(move || {
            let mut buf = [0u8; 65536];
            while !stop.load(Ordering::SeqCst) {
                match sock.recv_from(&mut buf) {
                    Ok((n, peer)) => {
                        logger.append(
                            &log_name,
                            json!({
                                "port": actual_port,
                                "peer": peer.port(),
                                "rx": hex_encode(&buf[..n]),
                            }),
                        );
                    }
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
        })?;
    Ok((name, actual_port, handle))
}

fn spawn_tcp_sink(
    host: &str,
    port: u16,
    logger: Arc<ParityLogWriter>,
    stop: Arc<AtomicBool>,
) -> Result<(String, u16, JoinHandle<()>)> {
    let listener = TcpListener::bind((host, port))
        .with_context(|| format!("failed to bind TCP sink {host}:{port}"))?;
    let actual_port = listener.local_addr()?.port();
    let name = tcp_sink_name(if port == 0 { actual_port } else { port });
    listener.set_nonblocking(true)?;
    let log_name = name.clone();
    let handle = std::thread::Builder::new()
        .name(format!("cardsim-tcp-{actual_port}"))
        .spawn(move || {
            let mut conns = Vec::new();
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        logger.append(
                            &log_name,
                            json!({
                                "port": actual_port,
                                "event": "connect",
                                "peer": peer.port(),
                            }),
                        );
                        let logger_c = Arc::clone(&logger);
                        let stop_c = Arc::clone(&stop);
                        let name_c = log_name.clone();
                        if let Ok(ch) = std::thread::Builder::new()
                            .name(format!("cardsim-tcp-conn-{actual_port}"))
                            .spawn(move || {
                                let mut buf = [0u8; 65536];
                                while !stop_c.load(Ordering::SeqCst) {
                                    match stream.read(&mut buf) {
                                        Ok(0) => break,
                                        Ok(n) => {
                                            logger_c.append(
                                                &name_c,
                                                json!({
                                                    "port": actual_port,
                                                    "rx": hex_encode(&buf[..n]),
                                                }),
                                            );
                                        }
                                        Err(ref e)
                                            if e.kind() == std::io::ErrorKind::WouldBlock
                                                || e.kind() == std::io::ErrorKind::TimedOut =>
                                        {
                                            continue;
                                        }
                                        Err(_) => break,
                                    }
                                }
                            })
                        {
                            conns.push(ch);
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for ch in conns {
                let _ = ch.join();
            }
        })?;
    Ok((name, actual_port, handle))
}

fn state_json(sim: &CardSimulator) -> Value {
    let st = sim.state_snapshot();
    let axes: Vec<Value> = st
        .axes
        .iter()
        .map(|ax| {
            json!({
                "pos": ax.pos,
                "vel": ax.vel,
                "target": ax.target,
                "speed": ax.speed,
                "mode": ax.mode,
                "alarm": ax.alarm,
                "homed": ax.homed,
                "busy": ax.busy(),
                "limit_pos": ax.limit_pos,
                "limit_neg": ax.limit_neg,
                "servo_alarm": ax.servo_alarm,
            })
        })
        .collect();
    json!({
        "ok": true,
        "port": sim.port(),
        "requests": sim.requests(),
        "outputs": st.outputs,
        "inputs": st.inputs,
        "da": st.da,
        "pwm": [st.pwm.0, st.pwm.1],
        "pwm_on": st.pwm_on,
        "control": st.control,
        "laser": st.laser,
        "laser_power": st.laser_power,
        "laser_sync": st.laser_sync,
        "fifo_running": st.fifo_running,
        "fifo_len": st.fifo.len(),
        "fifo_bytes": st.fifo_bytes,
        "fifo_seq": st.fifo_seq,
        "fifo_frames": st.fifo_frames,
        "fifo_duplicates": st.fifo_duplicates,
        "underruns": st.underruns,
        "program_active": st.program_active,
        "estop": st.estop,
        "alarm_w1": st.alarm_w1,
        "alarm_w2": st.alarm_w2,
        "zf_state": st.zf_state,
        "zf_height_um": st.zf_height_um,
        "marks": st.marks,
        "axes": axes,
    })
}

fn handle_control_cmd(sim: &CardSimulator, raw: &[u8], stop: &AtomicBool) -> Value {
    let val: Value = match serde_json::from_slice(raw) {
        Ok(v) => v,
        Err(e) => return json!({ "ok": false, "error": format!("invalid json: {e}") }),
    };
    let op = val.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "idle" => {
            let timeout_ms = val
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(5_000);
            let idle = if timeout_ms == 0 {
                let st = sim.state_snapshot();
                !st.fifo_running && st.fifo.is_empty() && st.axes.iter().all(|a| !a.busy())
            } else {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut done = false;
                while Instant::now() < deadline && !stop.load(Ordering::SeqCst) {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    let slice = rem.min(Duration::from_millis(50));
                    if sim.wait_idle(slice) {
                        done = true;
                        break;
                    }
                }
                done
            };
            json!({ "ok": true, "idle": idle })
        }
        "state" => state_json(sim),
        "ping" => json!({ "ok": true, "op": "ping" }),
        other => json!({ "ok": false, "error": format!("unknown op '{other}'") }),
    }
}

fn spawn_control_udp(
    host: &str,
    port: u16,
    sim: Arc<CardSimulator>,
    stop: Arc<AtomicBool>,
) -> Result<(u16, JoinHandle<()>)> {
    let sock = UdpSocket::bind((host, port))
        .with_context(|| format!("failed to bind control UDP socket {host}:{port}"))?;
    let actual_port = sock.local_addr()?.port();
    sock.set_read_timeout(Some(Duration::from_millis(50)))?;
    let handle = std::thread::Builder::new()
        .name(format!("cardsim-ctrl-{actual_port}"))
        .spawn(move || {
            let mut buf = [0u8; 4096];
            while !stop.load(Ordering::SeqCst) {
                match sock.recv_from(&mut buf) {
                    Ok((n, peer)) => {
                        let resp = handle_control_cmd(&sim, &buf[..n], &stop);
                        if let Ok(bytes) = serde_json::to_vec(&resp) {
                            let _ = sock.send_to(&bytes, peer);
                        }
                    }
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
        })?;
    Ok((actual_port, handle))
}

fn build_capture_callback(
    capture_jsonl: Option<&Path>,
    parity_logger: Option<Arc<ParityLogWriter>>,
) -> Result<Option<CaptureCallback>> {
    let jsonl_file = if let Some(path) = capture_jsonl {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        Some(Arc::new(Mutex::new(std::fs::File::create(path)?)))
    } else {
        None
    };

    if jsonl_file.is_none() && parity_logger.is_none() {
        return Ok(None);
    }

    Ok(Some(Arc::new(move |frame: CaptureFrame| {
        if let Some(ref file) = jsonl_file
            && let Ok(line) = serde_json::to_string(&frame)
            && let Ok(mut f) = file.lock()
        {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
        if let Some(ref logger) = parity_logger {
            logger.record_card_frame(&frame);
        }
    })))
}

/// Start [`CardSimulator`] plus optional `capture_sim.py`-compatible sinks and control UDP port.
pub fn start_cardsim_service(
    args: &CardSimArgs,
    stop: Arc<AtomicBool>,
    on_ready: Option<Box<dyn FnOnce(u16) + Send>>,
) -> Result<CardSimService> {
    let cfg = args.to_sim_config()?;
    let sim = CardSimulator::new(cfg);

    let parity_logger = if let Some(ref outdir) = args.parity_capture_dir {
        Some(Arc::new(ParityLogWriter::new(outdir)?))
    } else {
        None
    };

    let cb = build_capture_callback(args.capture_jsonl.as_deref(), parity_logger.clone())?;
    sim.set_capture_callback(cb);
    sim.start(true)?;
    let card_port = sim.port();

    let mut threads: Vec<JoinHandle<()>> = Vec::new();
    let mut control_port = None;
    let mut udp_sink_ports = Vec::new();
    let mut tcp_sink_ports = Vec::new();

    if let Some(ref logger) = parity_logger {
        let udp_ports = args.parsed_sink_udp_ports()?;
        let tcp_ports = args.parsed_sink_tcp_ports()?;
        if args.control_port != 0 && args.control_port == card_port {
            sim.stop();
            bail!(
                "control port {} collides with card simulator port {card_port}; pass e.g. --port 502 or a different --control-port",
                args.control_port
            );
        }
        for p in udp_ports {
            let (name, bound, h) =
                match spawn_udp_sink(&args.host, p, Arc::clone(logger), Arc::clone(&stop)) {
                    Ok(v) => v,
                    Err(e) => {
                        stop.store(true, Ordering::SeqCst);
                        for th in threads {
                            let _ = th.join();
                        }
                        sim.stop();
                        return Err(e);
                    }
                };
            udp_sink_ports.push((name, bound));
            threads.push(h);
        }
        for p in tcp_ports {
            let (name, bound, h) =
                match spawn_tcp_sink(&args.host, p, Arc::clone(logger), Arc::clone(&stop)) {
                    Ok(v) => v,
                    Err(e) => {
                        stop.store(true, Ordering::SeqCst);
                        for th in threads {
                            let _ = th.join();
                        }
                        sim.stop();
                        return Err(e);
                    }
                };
            tcp_sink_ports.push((name, bound));
            threads.push(h);
        }
        let (ctrl_bound, ctrl_h) = match spawn_control_udp(
            &args.host,
            args.control_port,
            Arc::clone(&sim),
            Arc::clone(&stop),
        ) {
            Ok(v) => v,
            Err(e) => {
                stop.store(true, Ordering::SeqCst);
                for th in threads {
                    let _ = th.join();
                }
                sim.stop();
                return Err(e);
            }
        };
        control_port = Some(ctrl_bound);
        threads.push(ctrl_h);
    }

    if let Some(cb) = on_ready {
        cb(card_port);
    }

    Ok(CardSimService {
        sim,
        card_port,
        control_port,
        udp_sink_ports,
        tcp_sink_ports,
        stop,
        threads: Mutex::new(threads),
        logger: parity_logger,
        stopped: AtomicBool::new(false),
    })
}

/// Starts a [`CardSimulator`] with optional JSONL frame capture, runs until `stop` becomes true.
pub fn run_cardsim(
    args: &CardSimArgs,
    stop: Arc<AtomicBool>,
    on_ready: Option<Box<dyn FnOnce(u16) + Send>>,
) -> Result<Arc<CardSimulator>> {
    let svc = start_cardsim_service(args, stop.clone(), on_ready)?;
    let sim = Arc::clone(&svc.sim);
    // Keep any parity sink/control threads alive until `stop` becomes true.
    let has_parity = svc.logger.is_some();
    if has_parity {
        std::thread::Builder::new()
            .name("cardsim-parity-reaper".into())
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(25));
                }
                svc.stop();
            })?;
    } else {
        // Avoid dropping `sim` early; `svc` only holds `stop` + empty threads when no parity mode.
        let _ = stop.load(Ordering::SeqCst);
        svc.stopped.store(true, Ordering::SeqCst);
    }
    Ok(sim)
}
