use super::SqlBrowser;
use crate::client::Config;
use async_trait::async_trait;
use futures_util::future::TryFutureExt;
use net::{TcpStream, UdpSocket};
use std::io;
use tokio::{
    net,
    time::{self, error::Elapsed, Duration},
};
use tracing::Level;

#[async_trait]
impl SqlBrowser for TcpStream {
    /// This method can be used to connect to SQL Server named instances
    /// when on a Windows paltform with the `sql-browser-tokio` feature
    /// enabled. Please see the crate examples for more detailed examples.
    async fn connect_named(builder: &Config) -> crate::Result<Self> {
        // GoGoSql patch: the resolved addresses are tried in a staggered race (RFC 8305), each
        // started `STAGGER` after the previous one, the first stream to connect winning. Upstream
        // tried them one after the other, so an address that never answers (`localhost`
        // resolving to `::1` first while the server listens on IPv4 only, a SYN dropped by a
        // firewall) held the connection until the caller's timeout and the next address was
        // never tried.
        const STAGGER: Duration = Duration::from_millis(250);
        let addrs: Vec<std::net::SocketAddr> = net::lookup_host(builder.get_addr()).await?.collect();
        let mut attempts = futures_util::stream::FuturesUnordered::new();
        for (index, addr) in addrs.into_iter().enumerate() {
            attempts.push(async move {
                time::sleep(STAGGER * index as u32).await;
                connect_one(builder, addr).await
            });
        }
        let mut last_error: Option<crate::error::Error> = None;
        while let Some(attempt) = futures_util::StreamExt::next(&mut attempts).await {
            match attempt {
                Ok(stream) => return Ok(stream),
                Err(e) => last_error = Some(e),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Could not resolve server host").into()
        }))
    }
}

/// One address of [`SqlBrowser::connect_named`]: the named instance's port resolved through the
/// SQL Browser first, when one is configured.
async fn connect_one(builder: &Config, mut addr: std::net::SocketAddr) -> crate::Result<TcpStream> {
    if let Some(ref instance_name) = builder.instance_name {
        // First resolve the instance to a port via the
        // SSRP protocol/MS-SQLR protocol [1]
        // [1] https://msdn.microsoft.com/en-us/library/cc219703.aspx

        let local_bind: std::net::SocketAddr = if addr.is_ipv4() {
            "0.0.0.0:0".parse().unwrap()
        } else {
            "[::]:0".parse().unwrap()
        };

        tracing::event!(
            Level::TRACE,
            "Connecting to instance `{}` using SQL Browser in port `{}`",
            instance_name,
            builder.get_port()
        );

        let msg = [&[4u8], instance_name.as_bytes()].concat();
        let mut buf = vec![0u8; 4096];

        let socket = UdpSocket::bind(&local_bind).await?;
        socket.send_to(&msg, &addr).await?;

        let timeout = Duration::from_millis(1000);

        let len = time::timeout(timeout, socket.recv(&mut buf))
            .map_err(|_: Elapsed| {
                crate::error::Error::Conversion(
                    format!(
                        "SQL browser timeout during resolving instance {}. Please check if browser is running in port {} and does the instance exist.",
                        instance_name,
                        builder.get_port(),
                    )
                    .into(),
                )
            })
            .await??;

        let port = super::get_port_from_sql_browser_reply(buf, len, instance_name)?;
        tracing::event!(Level::TRACE, "Found port `{}` from SQL Browser", port);
        addr.set_port(port);
    }
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}
