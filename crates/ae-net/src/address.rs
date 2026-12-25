//! Which part of the network an address is in.
//!
//! Spec: WICG Private Network Access §2.1 (IP address spaces).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// An address space, ordered from the most widely reachable to the least. A
/// request may go from a space to any that is not greater than it, without
/// further permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AddressSpace {
    /// The public internet.
    Public,
    /// The local network.
    Private,
    /// This machine.
    Loopback,
}

impl AddressSpace {
    /// The byte that stands for the space in a stored record.
    pub(crate) const fn as_byte(self) -> u8 {
        self as u8
    }

    /// The space [`Self::as_byte`] wrote.
    pub(crate) const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Public),
            1 => Some(Self::Private),
            2 => Some(Self::Loopback),
            _ => None,
        }
    }

    /// The space of `address`.
    #[must_use]
    pub fn of(address: IpAddr) -> Self {
        match address {
            IpAddr::V4(address) => Self::of_v4(address),
            IpAddr::V6(address) => address
                .to_ipv4_mapped()
                .map_or_else(|| Self::of_v6(address), Self::of_v4),
        }
    }

    fn of_v4(address: Ipv4Addr) -> Self {
        let [first, second, ..] = address.octets();
        // `0.0.0.0/8` reaches this host on the systems that accept it.
        if address.is_loopback() || first == 0 {
            Self::Loopback
        } else if address.is_private()
            || address.is_link_local()
            || (first == 100 && (64..128).contains(&second))
            || (first == 198 && (second == 18 || second == 19))
        {
            Self::Private
        } else {
            Self::Public
        }
    }

    fn of_v6(address: Ipv6Addr) -> Self {
        if address.is_loopback() || address.is_unspecified() {
            Self::Loopback
        } else if address.is_unique_local() || address.is_unicast_link_local() {
            Self::Private
        } else {
            Self::Public
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::AddressSpace;

    #[test]
    fn addresses_fall_in_their_space() -> Result<(), std::net::AddrParseError> {
        for (space, addresses) in [
            (
                AddressSpace::Loopback,
                &[
                    "127.0.0.1",
                    "127.8.9.10",
                    "0.0.0.0",
                    "::1",
                    "::",
                    "::ffff:127.0.0.1",
                ][..],
            ),
            (
                AddressSpace::Private,
                &[
                    "10.1.2.3",
                    "172.31.0.1",
                    "192.168.0.1",
                    "169.254.169.254",
                    "100.64.0.1",
                    "198.19.0.1",
                    "fd00::1",
                    "fe80::1",
                    "::ffff:10.0.0.1",
                ],
            ),
            (
                AddressSpace::Public,
                &["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111"],
            ),
        ] {
            for address in addresses {
                assert_eq!(
                    AddressSpace::of(address.parse::<IpAddr>()?),
                    space,
                    "{address}"
                );
            }
        }
        assert!(AddressSpace::Public < AddressSpace::Private);
        assert!(AddressSpace::Private < AddressSpace::Loopback);
        Ok(())
    }
}
