use ipnet::IpNet;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

/// Peers allowed to vouch for request metadata they forward.
///
/// A trusted upstream is a proxy, load balancer or gateway the deployment
/// declares in front of the server. Only requests whose connection comes
/// from one of these networks may set the client address
/// (`X-Forwarded-For`, `X-Real-IP`), the forwarded protocol
/// (`X-Forwarded-Proto`), an inbound request id, or trace context. One
/// declaration governs all of them.
///
/// The default trusts no peer, which is the safe choice when the server is
/// reachable directly. Cloning is cheap: the networks are shared.
///
/// # Examples
///
/// ```
/// use reinhardt_http::TrustedUpstreams;
/// use std::net::IpAddr;
///
/// let upstreams = TrustedUpstreams::parse(["10.0.0.0/8", "192.0.2.7"]).unwrap();
///
/// assert!(upstreams.is_trusted(&"10.1.2.3".parse::<IpAddr>().unwrap()));
/// assert!(upstreams.is_trusted(&"192.0.2.7".parse::<IpAddr>().unwrap()));
/// assert!(!upstreams.is_trusted(&"203.0.113.9".parse::<IpAddr>().unwrap()));
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TrustedUpstreams {
	networks: Arc<[IpNet]>,
}

impl TrustedUpstreams {
	/// Trust no peer.
	pub fn none() -> Self {
		Self::default()
	}

	/// Trust the given addresses or networks.
	///
	/// A bare [`IpAddr`] trusts exactly that address.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::TrustedUpstreams;
	/// use std::net::{IpAddr, Ipv4Addr};
	///
	/// let proxy = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
	/// let upstreams = TrustedUpstreams::new([proxy]);
	/// assert!(upstreams.is_trusted(&proxy));
	/// ```
	pub fn new<N: Into<IpNet>>(networks: impl IntoIterator<Item = N>) -> Self {
		Self {
			networks: networks
				.into_iter()
				.map(|network| canonicalize_network(network.into()))
				.collect(),
		}
	}

	/// Parse addresses (`10.0.0.1`) and CIDR networks (`10.0.0.0/8`).
	///
	/// # Errors
	///
	/// Returns [`InvalidTrustedUpstream`] naming the first entry that is
	/// neither an IP address nor a CIDR network.
	pub fn parse<S: AsRef<str>>(
		entries: impl IntoIterator<Item = S>,
	) -> Result<Self, InvalidTrustedUpstream> {
		let networks = entries
			.into_iter()
			.map(|entry| {
				let entry = entry.as_ref().trim();
				entry
					.parse::<IpNet>()
					.or_else(|_| entry.parse::<IpAddr>().map(IpNet::from))
					.map_err(|_| InvalidTrustedUpstream {
						entry: entry.to_owned(),
					})
			})
			.collect::<Result<Vec<_>, _>>()?;
		Ok(Self::new(networks))
	}

	/// Whether `addr` belongs to a trusted upstream.
	///
	/// IPv4-mapped IPv6 addresses (`::ffff:10.0.0.1`) match both IPv4 networks
	/// and IPv6 networks (such as `::/0` or `::ffff:10.0.0.0/104`), because
	/// dual-stack listeners report IPv4 peers in mapped form.
	pub fn is_trusted(&self, addr: &IpAddr) -> bool {
		let canonical = addr.to_canonical();
		self.networks.iter().any(|network| {
			network.contains(&canonical) || (canonical != *addr && network.contains(addr))
		})
	}

	/// Whether any upstream is trusted.
	pub fn has_trusted_upstreams(&self) -> bool {
		!self.networks.is_empty()
	}

	/// The trusted networks.
	pub fn networks(&self) -> &[IpNet] {
		&self.networks
	}
}

impl fmt::Debug for TrustedUpstreams {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list().entries(self.networks.iter()).finish()
	}
}

/// Normalize a trusted network, converting IPv4-mapped IPv6 addresses and
/// sub-networks (`::ffff:0:0/96` or more specific) to their IPv4 form so
/// dual-stack peers match regardless of how the entry was written.
fn canonicalize_network(network: IpNet) -> IpNet {
	let truncated = network.trunc();
	if let IpNet::V6(v6) = truncated
		&& v6.prefix_len() >= 96
		&& let Some(v4) = v6.network().to_ipv4_mapped()
		&& let Ok(net) = ipnet::Ipv4Net::new(v4, v6.prefix_len() - 96)
	{
		return IpNet::V4(net.trunc());
	}
	truncated
}

/// An entry that is neither an IP address nor a CIDR network.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid trusted upstream `{entry}`: expected an IP address or a CIDR network")]
pub struct InvalidTrustedUpstream {
	/// The rejected entry.
	pub entry: String,
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	#[case("10.0.0.0/8", "10.255.0.1", true)]
	#[case("10.0.0.0/8", "11.0.0.1", false)]
	#[case("192.0.2.7", "192.0.2.7", true)]
	#[case("192.0.2.7", "192.0.2.8", false)]
	#[case("10.0.0.0/8", "::ffff:10.0.0.1", true)]
	#[case("::ffff:10.0.0.1", "::ffff:10.0.0.1", true)]
	#[case("::ffff:10.0.0.1", "10.0.0.1", true)]
	#[case("::ffff:10.0.0.0/104", "::ffff:10.0.0.1", true)]
	#[case("::ffff:10.0.0.0/104", "10.255.0.1", true)]
	#[case("::/0", "::ffff:10.0.0.1", true)]
	#[case("2001:db8::/32", "2001:db8::1", true)]
	#[case("2001:db8::/32", "2001:db9::1", false)]
	fn is_trusted_matches_networks(
		#[case] entry: &str,
		#[case] peer: &str,
		#[case] expected: bool,
	) {
		// Arrange
		let upstreams = TrustedUpstreams::parse([entry]).unwrap();

		// Act
		let trusted = upstreams.is_trusted(&peer.parse().unwrap());

		// Assert
		assert_eq!(trusted, expected);
	}

	#[rstest]
	fn parse_names_the_invalid_entry() {
		// Act
		let error = TrustedUpstreams::parse(["10.0.0.0/8", "proxy.internal"]).unwrap_err();

		// Assert
		assert_eq!(error.entry, "proxy.internal");
	}

	#[rstest]
	fn none_trusts_no_peer() {
		// Arrange
		let upstreams = TrustedUpstreams::none();

		// Act / Assert
		assert!(!upstreams.has_trusted_upstreams());
		assert!(!upstreams.is_trusted(&"127.0.0.1".parse().unwrap()));
	}
}
