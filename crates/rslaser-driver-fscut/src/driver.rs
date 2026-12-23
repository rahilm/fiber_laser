//! Top-level [`FscutDriver`] implementing `rslaser_hal::MachineDriver`.

use crate::classifier::FscutClassifier;
use crate::compiler::FscutCompiler;
use crate::session::{FscutSession, Mcc100TcpFrameTransport, fscut_capabilities};
use crate::sim::{FscutCardSim, FscutSimLink};
use rslaser_hal::{
    Clock, DriverCommandClassifier, DriverSession, DuplexKind, EndpointUri, HalError,
    JobBackendCompiler, MachineCapabilities, MachineDriver, MachineProfile, SealedTransport,
    SimBackend, TcpStreamTransport, UdpDatagramTransport,
};
use std::sync::Arc;
use std::time::Duration;

/// Pluggable fiber-laser driver for the FSCUT / MCC100 step-FIFO motion card.
#[derive(Debug, Default)]
pub struct FscutDriver {
    compiler: Arc<FscutCompiler>,
    classifier: Arc<FscutClassifier>,
}

impl FscutDriver {
    pub fn new() -> Self {
        Self {
            compiler: Arc::new(FscutCompiler::new()),
            classifier: Arc::new(FscutClassifier::new()),
        }
    }
}

impl MachineDriver for FscutDriver {
    fn kind(&self) -> &'static str {
        "fscut"
    }

    fn display_name(&self) -> &'static str {
        "FSCUT / MCC100 Fiber Laser"
    }

    fn static_capabilities(&self) -> MachineCapabilities {
        fscut_capabilities()
    }

    fn compiler(&self) -> Arc<dyn JobBackendCompiler> {
        Arc::clone(&self.compiler) as Arc<dyn JobBackendCompiler>
    }

    fn classifier(&self) -> Arc<dyn DriverCommandClassifier> {
        Arc::clone(&self.classifier) as Arc<dyn DriverCommandClassifier>
    }

    fn open(
        &self,
        profile: &MachineProfile,
        clock: Arc<dyn Clock>,
        sim: Option<Arc<dyn SimBackend>>,
    ) -> Result<(Box<dyn DriverSession>, SealedTransport), HalError> {
        let ppm = profile
            .driver_params
            .get("pulses_per_mm")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(100.0);
        let period_ms = profile
            .driver_params
            .get("period_ms")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(1.0);

        match &profile.endpoint {
            EndpointUri::Udp {
                host,
                port,
                local_port,
            } => {
                let dg = UdpDatagramTransport::open_with_clock(
                    host,
                    *port,
                    *local_port,
                    Arc::clone(&clock),
                )?;
                let transport = SealedTransport::from_datagram(
                    profile.endpoint.clone(),
                    DuplexKind::FullDuplexDualChannel,
                    Box::new(dg),
                );
                let session = FscutSession::new(profile.clone(), clock, None);
                Ok((Box::new(session), transport))
            }
            EndpointUri::Tcp { host, port } => {
                let timeout =
                    Duration::from_millis(profile.safety_deadlines.link_timeout_ms.max(100) as u64);
                let tcp =
                    TcpStreamTransport::open_with_clock(host, *port, timeout, Arc::clone(&clock))?;
                let framed = Mcc100TcpFrameTransport::new(tcp);
                let transport = SealedTransport::from_datagram(
                    profile.endpoint.clone(),
                    DuplexKind::FullDuplexDualChannel,
                    Box::new(framed),
                );
                let session = FscutSession::new(profile.clone(), clock, None);
                Ok((Box::new(session), transport))
            }
            EndpointUri::Sim { .. } => {
                let card_sim = if let Some(existing) = sim {
                    if let Some(s) = existing.as_any().downcast_ref::<FscutCardSim>() {
                        Arc::new(s.clone())
                    } else {
                        FscutCardSim::new(ppm, period_ms)
                    }
                } else {
                    FscutCardSim::new(ppm, period_ms)
                };
                let link = FscutSimLink::new(Arc::clone(&card_sim), Arc::clone(&clock));
                let transport = SealedTransport::from_datagram(
                    profile.endpoint.clone(),
                    DuplexKind::Sim,
                    Box::new(link),
                );
                let session = FscutSession::new(profile.clone(), clock, Some(card_sim));
                Ok((Box::new(session), transport))
            }
            other => Err(HalError::Unsupported(format!(
                "fscut driver does not support endpoint scheme '{}'",
                other.scheme()
            ))),
        }
    }

    fn create_simulator(&self, profile: &MachineProfile) -> Option<Arc<dyn SimBackend>> {
        let ppm = profile
            .driver_params
            .get("pulses_per_mm")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(100.0);
        let period_ms = profile
            .driver_params
            .get("period_ms")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(1.0);
        Some(FscutCardSim::new(ppm, period_ms))
    }
}
