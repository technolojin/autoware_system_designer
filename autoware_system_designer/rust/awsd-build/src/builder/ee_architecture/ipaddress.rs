// Copyright 2026 TIER IV, inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! IP addresses and networks as Python's `ipaddress` module reads and writes them: what `ip_address` and
//! `ip_network` take and refuse, and the text `str` gives of what they return.

use std::fmt;

use awsd_base::Value;

const V4_BITS: u32 = 32;
const V6_BITS: u32 = 128;
const HEXTET_COUNT: usize = 8;

/// An address `ip_address` returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IpAddress {
    V4(u32),
    V6 { ip: u128, scope_id: Option<String> },
}

impl IpAddress {
    pub(crate) fn version(&self) -> u8 {
        match self {
            IpAddress::V4(_) => 4,
            IpAddress::V6 { .. } => 6,
        }
    }

    fn bits(&self) -> u128 {
        match self {
            IpAddress::V4(ip) => u128::from(*ip),
            IpAddress::V6 { ip, .. } => *ip,
        }
    }
}

impl fmt::Display for IpAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpAddress::V4(ip) => {
                let octets = ip.to_be_bytes();
                write!(f, "{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
            }
            IpAddress::V6 { ip, scope_id } => {
                f.write_str(&compressed_hextets(*ip))?;
                match scope_id {
                    Some(scope_id) if !scope_id.is_empty() => write!(f, "%{scope_id}"),
                    _ => Ok(()),
                }
            }
        }
    }
}

/// The hextets of an address with its longest run of two or more zero hextets, the first of them, left out.
fn compressed_hextets(ip: u128) -> String {
    let mut hextets: Vec<String> = (0..HEXTET_COUNT)
        .map(|index| format!("{:x}", (ip >> (16 * (HEXTET_COUNT - 1 - index))) & 0xffff))
        .collect();
    let (mut best_start, mut best_len) = (0, 0);
    let (mut start, mut len) = (0, 0);
    for (index, hextet) in hextets.iter().enumerate() {
        if hextet == "0" {
            if len == 0 {
                start = index;
            }
            len += 1;
            if len > best_len {
                (best_start, best_len) = (start, len);
            }
        } else {
            len = 0;
        }
    }
    if best_len > 1 {
        let best_end = best_start + best_len;
        if best_end == hextets.len() {
            hextets.push(String::new());
        }
        hextets.splice(best_start..best_end, [String::new()]);
        if best_start == 0 {
            hextets.insert(0, String::new());
        }
    }
    hextets.join(":")
}

fn parse_octet(octet: &str) -> Option<u32> {
    if octet.is_empty() || !octet.bytes().all(|byte| byte.is_ascii_digit()) || octet.len() > 3 {
        return None;
    }
    if octet != "0" && octet.starts_with('0') {
        return None;
    }
    octet.parse::<u32>().ok().filter(|value| *value <= 255)
}

fn v4_from_string(text: &str) -> Option<u32> {
    let octets: Vec<&str> = text.split('.').collect();
    if text.is_empty() || octets.len() != 4 {
        return None;
    }
    octets
        .iter()
        .try_fold(0u32, |ip, octet| Some((ip << 8) | parse_octet(octet)?))
}

fn parse_hextet(hextet: &str) -> Option<u128> {
    if hextet.is_empty() || hextet.len() > 4 || !hextet.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(hextet, 16).ok()
}

fn v6_from_string(text: &str) -> Option<u128> {
    if text.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = text.split(':').map(str::to_string).collect();
    if parts.len() < 3 {
        return None;
    }
    // An IPv4-style suffix stands for the last two hextets.
    if parts.last().is_some_and(|last| last.contains('.')) {
        let v4 = v4_from_string(&parts.pop()?)?;
        parts.push(format!("{:x}", (v4 >> 16) & 0xffff));
        parts.push(format!("{:x}", v4 & 0xffff));
    }
    if parts.len() > HEXTET_COUNT + 1 {
        return None;
    }
    // An empty part away from both ends is the `::` that stands for a run of zeroes.
    let mut skip_index = None;
    for (index, part) in parts.iter().enumerate().take(parts.len() - 1).skip(1) {
        if part.is_empty() {
            if skip_index.is_some() {
                return None;
            }
            skip_index = Some(index);
        }
    }
    let (first_empty, last_empty) = (parts[0].is_empty(), parts[parts.len() - 1].is_empty());
    let (parts_hi, parts_lo, parts_skipped) = match skip_index {
        Some(skip_index) => {
            let mut parts_hi = skip_index;
            let mut parts_lo = parts.len() - skip_index - 1;
            if first_empty {
                parts_hi -= 1;
                if parts_hi != 0 {
                    return None;
                }
            }
            if last_empty {
                parts_lo -= 1;
                if parts_lo != 0 {
                    return None;
                }
            }
            if parts_hi + parts_lo > HEXTET_COUNT - 1 {
                return None;
            }
            (parts_hi, parts_lo, HEXTET_COUNT - (parts_hi + parts_lo))
        }
        None => {
            if parts.len() != HEXTET_COUNT || first_empty || last_empty {
                return None;
            }
            (parts.len(), 0, 0)
        }
    };
    let mut ip: u128 = 0;
    for part in &parts[..parts_hi] {
        ip = (ip << 16) | parse_hextet(part)?;
    }
    // A shift by all 128 bits, of an address that is `::` alone, leaves zero.
    ip = ip.checked_shl(16 * parts_skipped as u32).unwrap_or(0);
    for part in &parts[parts.len() - parts_lo..] {
        ip = (ip << 16) | parse_hextet(part)?;
    }
    Some(ip)
}

/// Integer of a value Python takes as an `int`: a bool is one.
fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Int(integer) => Some(*integer),
        _ => None,
    }
}

fn v4_address(address: &Value) -> Option<IpAddress> {
    if let Some(integer) = integer(address) {
        return u32::try_from(integer).ok().map(IpAddress::V4);
    }
    v4_address_text(&address.py_str())
}

fn v4_address_text(text: &str) -> Option<IpAddress> {
    if text.contains('/') {
        return None;
    }
    v4_from_string(text).map(IpAddress::V4)
}

fn v6_address(address: &Value) -> Option<IpAddress> {
    if let Some(integer) = integer(address) {
        return u128::try_from(integer)
            .ok()
            .map(|ip| IpAddress::V6 { ip, scope_id: None });
    }
    v6_address_text(&address.py_str())
}

fn v6_address_text(text: &str) -> Option<IpAddress> {
    if text.contains('/') {
        return None;
    }
    let (text, scope_id) = match text.split_once('%') {
        None => (text, None),
        Some((_, scope_id)) if scope_id.is_empty() || scope_id.contains('%') => return None,
        Some((text, scope_id)) => (text, Some(scope_id.to_string())),
    };
    v6_from_string(text).map(|ip| IpAddress::V6 { ip, scope_id })
}

/// `ipaddress.ip_address(address)`; None where Python raises `ValueError`.
pub(crate) fn ip_address(address: &Value) -> Option<IpAddress> {
    v4_address(address).or_else(|| v6_address(address))
}

/// `ipaddress.ip_address(text)` of a string.
pub(crate) fn ip_address_text(text: &str) -> Option<IpAddress> {
    v4_address_text(text).or_else(|| v6_address_text(text))
}

/// A network `ip_network` returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IpNetwork {
    network_address: IpAddress,
    prefixlen: u32,
}

impl IpNetwork {
    pub(crate) fn version(&self) -> u8 {
        self.network_address.version()
    }

    fn netmask(&self) -> u128 {
        let bits = if self.version() == 4 { V4_BITS } else { V6_BITS };
        netmask(self.prefixlen, bits)
    }

    /// `address in network`: false for an address of the other version.
    pub(crate) fn contains(&self, address: &IpAddress) -> bool {
        self.version() == address.version() && address.bits() & self.netmask() == self.network_address.bits()
    }
}

impl fmt::Display for IpNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network_address, self.prefixlen)
    }
}

/// The mask of a prefix length in an address of `bits` bits.
fn netmask(prefixlen: u32, bits: u32) -> u128 {
    let all_ones = if bits == V6_BITS {
        u128::MAX
    } else {
        (1u128 << bits) - 1
    };
    match bits - prefixlen {
        0 => all_ones,
        host_bits if host_bits >= 128 => 0,
        host_bits => all_ones ^ ((1u128 << host_bits) - 1),
    }
}

/// Prefix length written as a number: ASCII digits only, no sign and no white space.
fn prefix_from_prefix_string(text: &str, bits: u32) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // A number too long to read is above every prefix length.
    text.parse::<u32>().ok().filter(|prefixlen| *prefixlen <= bits)
}

/// Prefix length of a mask of ones followed by zeroes.
fn prefix_from_ip_int(ip: u32) -> Option<u32> {
    let trailing_zeroes = if ip == 0 { V4_BITS } else { ip.trailing_zeros() };
    let prefixlen = V4_BITS - trailing_zeroes;
    let leading_ones = u64::from(ip) >> trailing_zeroes;
    (leading_ones == (1u64 << prefixlen) - 1).then_some(prefixlen)
}

/// Prefix length written as a netmask or as a hostmask in dotted form.
fn prefix_from_ip_string(text: &str) -> Option<u32> {
    let ip = v4_from_string(text)?;
    prefix_from_ip_int(ip).or_else(|| prefix_from_ip_int(ip ^ u32::MAX))
}

/// Why a text is no network of one version.
enum NetworkFault {
    /// `AddressValueError` or `NetmaskValueError`: the other version is tried.
    NoNetwork,
    /// `ValueError`: the address has bits set outside its prefix, and no other version is tried.
    HostBits,
}

/// The address and the prefix part of a network: an integer is an address with every bit in its prefix.
enum Parts<'a> {
    Integer(&'a Value),
    Text(&'a str, Option<&'a str>),
}

fn network(parts: &Parts, bits: u32) -> Result<IpNetwork, NetworkFault> {
    let fault = NetworkFault::NoNetwork;
    let (network_address, prefixlen) = match parts {
        Parts::Integer(address) => {
            let address = if bits == V4_BITS {
                v4_address(address)
            } else {
                v6_address(address)
            };
            (address.ok_or(fault)?, bits)
        }
        Parts::Text(address, mask) => {
            let address = if bits == V4_BITS {
                v4_address_text(address)
            } else {
                v6_address_text(address)
            };
            let address = address.ok_or(NetworkFault::NoNetwork)?;
            let prefixlen = match mask {
                None => bits,
                Some(mask) if bits == V4_BITS => prefix_from_prefix_string(mask, bits)
                    .or_else(|| prefix_from_ip_string(mask))
                    .ok_or(fault)?,
                Some(mask) => prefix_from_prefix_string(mask, bits).ok_or(fault)?,
            };
            (address, prefixlen)
        }
    };
    if network_address.bits() & netmask(prefixlen, bits) != network_address.bits() {
        return Err(NetworkFault::HostBits);
    }
    Ok(IpNetwork {
        network_address,
        prefixlen,
    })
}

/// `ipaddress.ip_network(address)`, strict; None where Python raises `ValueError`.
pub(crate) fn ip_network(address: &Value) -> Option<IpNetwork> {
    let text;
    let parts = if integer(address).is_some() {
        Parts::Integer(address)
    } else {
        text = address.py_str();
        let mut split = text.split('/');
        match (split.next(), split.next(), split.next()) {
            (Some(address), mask, None) => Parts::Text(address, mask),
            _ => return None,
        }
    };
    match network(&parts, V4_BITS) {
        Ok(network) => Some(network),
        Err(NetworkFault::HostBits) => None,
        Err(NetworkFault::NoNetwork) => network(&parts, V6_BITS).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> Option<String> {
        ip_address(&Value::from(text)).map(|address| address.to_string())
    }

    fn network_of(text: &str) -> Option<String> {
        ip_network(&Value::from(text)).map(|network| network.to_string())
    }

    #[test]
    fn addresses_are_read_and_written_as_python_does() {
        assert_eq!(address("10.0.1.1").as_deref(), Some("10.0.1.1"));
        assert_eq!(address("10.0.1.01"), None);
        assert_eq!(address("10.0.1"), None);
        assert_eq!(address(" 10.0.1.1"), None);
        assert_eq!(address("2001:DB8::1").as_deref(), Some("2001:db8::1"));
        assert_eq!(address("::").as_deref(), Some("::"));
        assert_eq!(address("0:0:0:0:0:0:0:1").as_deref(), Some("::1"));
        assert_eq!(address("1:0:0:2:0:0:0:3").as_deref(), Some("1:0:0:2::3"));
        assert_eq!(address("::ffff:1.2.3.4").as_deref(), Some("::ffff:102:304"));
        assert_eq!(address("fe80::1%eth0").as_deref(), Some("fe80::1%eth0"));
        assert_eq!(address("fe80::1%"), None);
        assert_eq!(address("1::2::3"), None);
        assert_eq!(address("1:2:3:4:5:6:7::"), Some("1:2:3:4:5:6:7:0".to_string()));
        assert_eq!(
            ip_address(&Value::Int(5)).map(|a| a.to_string()).as_deref(),
            Some("0.0.0.5")
        );
        assert_eq!(
            ip_address(&Value::Bool(true)).map(|a| a.to_string()).as_deref(),
            Some("0.0.0.1")
        );
        assert_eq!(
            ip_address(&Value::Int(1 << 32)).map(|a| a.to_string()).as_deref(),
            Some("::1:0:0")
        );
        assert_eq!(ip_address(&Value::Int(-1)), None);
        assert_eq!(ip_address(&Value::Float(1.5)), None);
        assert_eq!(ip_address(&Value::Null), None);
    }

    #[test]
    fn networks_are_strict_and_take_masks_in_dotted_form() {
        assert_eq!(network_of("10.0.1.0/24").as_deref(), Some("10.0.1.0/24"));
        assert_eq!(network_of("10.0.1.1/24"), None);
        assert_eq!(network_of("10.0.1.0/255.255.255.0").as_deref(), Some("10.0.1.0/24"));
        assert_eq!(network_of("10.0.1.0/0.0.0.255").as_deref(), Some("10.0.1.0/24"));
        assert_eq!(network_of("10.0.1.0/255.0.255.0"), None);
        assert_eq!(network_of("10.0.1.1").as_deref(), Some("10.0.1.1/32"));
        assert_eq!(network_of("0.0.0.0/0").as_deref(), Some("0.0.0.0/0"));
        assert_eq!(network_of("10.0.1.0/33"), None);
        assert_eq!(network_of("10.0.1.0/24/1"), None);
        assert_eq!(network_of("10.0.1.0/"), None);
        assert_eq!(network_of("2001:db8::/32").as_deref(), Some("2001:db8::/32"));
        assert_eq!(network_of("2001:db8::1/32"), None);
        assert_eq!(network_of("::/0").as_deref(), Some("::/0"));
        assert_eq!(
            ip_network(&Value::Int(5)).map(|n| n.to_string()).as_deref(),
            Some("0.0.0.5/32")
        );
        let network = ip_network(&Value::from("10.0.1.0/24")).unwrap();
        assert!(network.contains(&ip_address(&Value::from("10.0.1.9")).unwrap()));
        assert!(!network.contains(&ip_address(&Value::from("10.0.2.9")).unwrap()));
        assert!(!network.contains(&ip_address(&Value::from("::a00:109")).unwrap()));
    }
}
