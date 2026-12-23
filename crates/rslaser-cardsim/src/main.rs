use anyhow::Result;
use clap::Parser;
use rslaser_cardsim::{CardSimArgs, start_cardsim_service};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn main() -> Result<()> {
    let args = CardSimArgs::parse();
    let stop = Arc::new(AtomicBool::new(false));
    let svc = start_cardsim_service(&args, stop.clone(), None)?;
    if args.parity_capture_dir.is_some() {
        println!(
            "capture ready card={} ctrl={} udp={:?} tcp={:?}",
            svc.card_port,
            svc.control_port.unwrap_or(0),
            svc.udp_sink_ports,
            svc.tcp_sink_ports
        );
    } else {
        println!("rslaser-cardsim listening on port {}", svc.card_port);
    }
    let _ = std::io::stdout().flush();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    svc.stop();
    Ok(())
}
