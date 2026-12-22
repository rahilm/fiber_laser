//! Datagram/stream link trait (`pub(crate)` socket sealing in [`MotionController`]).

use crate::client::DRAIN_MAX;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LinkError {
    #[error("link timeout")]
    Timeout,
    #[error("link closed")]
    Closed,
    #[error("link IO error: {0}")]
    Io(#[from] io::Error),
    #[error("link protocol error: {0}")]
    Protocol(String),
}

pub trait DatagramLink: Send {
    fn send(&mut self, data: &[u8]) -> Result<(), LinkError>;
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, LinkError>;
    fn drain(&mut self);
    fn close(&mut self);
}

pub type LinkFactory = Arc<dyn Fn() -> Box<dyn DatagramLink> + Send + Sync>;

pub(crate) enum SocketLink {
    Udp { sock: UdpSocket, peer: String },
    Tcp { stream: TcpStream, rxbuf: Vec<u8> },
    Closed,
}

impl SocketLink {
    pub(crate) fn open_udp(host: &str, port: u16) -> Result<Self, LinkError> {
        let sock = UdpSocket::bind("0.0.0.0:0")?;
        let peer = format!("{host}:{port}");
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        sock.set_write_timeout(Some(Duration::from_millis(500)))?;
        Ok(Self::Udp { sock, peer })
    }

    pub(crate) fn open_tcp(
        host: &str,
        port: u16,
        connect_wait: Duration,
    ) -> Result<Self, LinkError> {
        let addr = format!("{host}:{port}")
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| {
                LinkError::Io(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "cannot resolve card address",
                ))
            })?;
        let stream = TcpStream::connect_timeout(&addr, connect_wait)?;
        let _ = stream.set_nodelay(true);
        Ok(Self::Tcp {
            stream,
            rxbuf: Vec::new(),
        })
    }
}

impl DatagramLink for SocketLink {
    fn send(&mut self, data: &[u8]) -> Result<(), LinkError> {
        match self {
            Self::Udp { sock, peer } => {
                sock.send_to(data, peer.as_str())?;
                Ok(())
            }
            Self::Tcp { stream, .. } => {
                stream.write_all(data)?;
                Ok(())
            }
            Self::Closed => Err(LinkError::Closed),
        }
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, LinkError> {
        match self {
            Self::Udp { sock, .. } => {
                let wait = timeout.max(Duration::from_millis(1));
                sock.set_read_timeout(Some(wait))?;
                let mut buf = [0u8; 2048];
                match sock.recv_from(&mut buf) {
                    Ok((n, _)) => Ok(Some(buf[..n].to_vec())),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        Ok(None)
                    }
                    Err(e) => Err(LinkError::Io(e)),
                }
            }
            Self::Tcp { stream, rxbuf } => {
                let deadline = Instant::now() + timeout;
                loop {
                    if rxbuf.len() >= 6 {
                        let ln = u16::from_be_bytes([rxbuf[4], rxbuf[5]]) as usize;
                        if rxbuf.len() >= 6 + ln {
                            let fr = rxbuf[..6 + ln].to_vec();
                            rxbuf.drain(0..6 + ln);
                            return Ok(Some(fr));
                        }
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Ok(None);
                    }
                    stream
                        .set_read_timeout(Some((deadline - now).max(Duration::from_millis(1))))?;
                    let mut chunk = [0u8; 4096];
                    match stream.read(&mut chunk) {
                        Ok(0) => return Err(LinkError::Closed),
                        Ok(n) => rxbuf.extend_from_slice(&chunk[..n]),
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            return Ok(None);
                        }
                        Err(e) => return Err(LinkError::Io(e)),
                    }
                }
            }
            Self::Closed => Err(LinkError::Closed),
        }
    }

    fn drain(&mut self) {
        if let Self::Udp { sock, .. } = self {
            let _ = sock.set_nonblocking(true);
            let mut buf = [0u8; 2048];
            for _ in 0..DRAIN_MAX {
                match sock.recv_from(&mut buf) {
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            let _ = sock.set_nonblocking(false);
        }
    }

    fn close(&mut self) {
        *self = Self::Closed;
    }
}
