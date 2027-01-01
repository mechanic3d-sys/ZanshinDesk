//! Race only verified streams. No candidate receives HTTP bytes before winning.
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::{
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_rustls::{
    rustls::{self, pki_types::ServerName},
    TlsConnector,
};
use tokio_tungstenite::MaybeTlsStream;
use url::Url;

type Stream = MaybeTlsStream<TcpStream>;

#[derive(Clone, Default)]
pub struct Dialer(Arc<Mutex<Option<(IpAddr, Instant)>>>);

fn prioritize(addrs: &mut [SocketAddr], last: Option<(IpAddr, Instant)>) {
    if let Some((ip, when)) = last {
        if when.elapsed() < Duration::from_secs(45) {
            addrs.sort_by_key(|addr| addr.ip() != ip);
        }
    }
}

async fn race<T, F: Future<Output = io::Result<T>>>(
    addresses: Vec<SocketAddr>,
    connect: impl Fn(SocketAddr) -> F,
) -> io::Result<(SocketAddr, T)> {
    let mut tasks = FuturesUnordered::new();
    for (i, addr) in addresses.into_iter().enumerate() {
        let start = &connect;
        tasks.push(async move {
            sleep(Duration::from_millis(300 * i as u64)).await;
            let socket = timeout(Duration::from_secs(5), start(addr)).await??;
            Ok::<_, io::Error>((addr, socket))
        });
    }
    let mut failure = io::Error::new(io::ErrorKind::NotFound, "no DNS addresses");
    while let Some(result) = tasks.next().await {
        match result {
            Ok(winner) => return Ok(winner), // dropping other futures closes their sockets
            Err(err) => failure = err,
        }
    }
    Err(failure)
}

impl Dialer {
    pub async fn open(&self, url: &Url) -> io::Result<Stream> {
        let host = url
            .host_str()
            .ok_or(io::ErrorKind::InvalidInput)?
            .trim_matches(&['[', ']'][..]);
        let port = url
            .port_or_known_default()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let mut seen = std::collections::HashSet::new();
        let mut addresses: Vec<_> = tokio::net::lookup_host((host, port))
            .await?
            .filter(|addr| seen.insert(*addr))
            .collect();
        prioritize(&mut addresses, *self.0.lock().unwrap());
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_root_certificates(rustls::RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            ))
            .with_no_client_auth();
        let tls = TlsConnector::from(Arc::new(config));
        let result = race(addresses, |addr| {
            let tls = tls.clone();
            async move {
                let tcp = TcpStream::connect(addr).await?;
                tcp.set_nodelay(true)?;
                if matches!(url.scheme(), "http" | "ws") {
                    return Ok(MaybeTlsStream::Plain(tcp));
                }
                let name = ServerName::try_from(host.to_owned())
                    .map_err(|_| io::ErrorKind::InvalidInput)?;
                Ok(MaybeTlsStream::Rustls(tls.connect(name, tcp).await?))
            }
        })
        .await;
        *self.0.lock().unwrap() = result.as_ref().ok().map(|(a, _)| (a.ip(), Instant::now()));
        result.map(|(_, stream)| stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ips() -> Vec<SocketAddr> {
        vec![
            "127.0.0.1:443".parse().unwrap(),
            "127.0.0.2:443".parse().unwrap(),
        ]
    }
    #[tokio::test]
    async fn stalled_handshake_and_refused_address() {
        for stall in [true, false] {
            let list = ips();
            let first = list[0];
            let result = race(list, |addr| async move {
                if addr != first {
                    return Ok(42);
                }
                if stall {
                    std::future::pending::<()>().await;
                }
                Err(io::ErrorKind::ConnectionRefused.into())
            })
            .await
            .unwrap();
            assert_eq!(result, (ips()[1], 42));
        }
    }
    #[tokio::test]
    async fn no_valid_route() {
        assert!(race(ips(), |_| async {
            Err::<(), _>(io::ErrorKind::InvalidData.into())
        })
        .await
        .is_err());
    }
    #[test]
    fn updated_dns_and_network() {
        let mut list = ips();
        let last = list[1];
        prioritize(&mut list, Some((last.ip(), Instant::now())));
        assert_eq!(list[0], last);
        list.remove(0);
        prioritize(&mut list, Some((last.ip(), Instant::now())));
        assert_eq!(list, &ips()[..1]);
    }
}
