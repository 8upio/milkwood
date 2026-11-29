//! Just enough STUN (RFC 8489) to learn the public address of a socket: one
//! binding request, one response.

use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};

const MAGIC: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];

/// A binding request with the given transaction id.
pub fn binding_request(transaction: [u8; 12]) -> [u8; 20] {
    let mut packet = [0u8; 20];
    packet[..2].copy_from_slice(&[0x00, 0x01]); // binding request, length 0
    packet[4..8].copy_from_slice(&MAGIC);
    packet[8..].copy_from_slice(&transaction);
    packet
}

/// The mapped address from a binding success response to `transaction`.
/// `None` for any other packet.
pub fn mapped_address(packet: &[u8], transaction: [u8; 12]) -> Option<SocketAddr> {
    if packet.len() < 20
        || packet[..2] != [0x01, 0x01]
        || packet[4..8] != MAGIC
        || packet[8..20] != transaction
    {
        return None;
    }
    let length = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    let mut attributes = packet.get(20..20 + length)?;
    while attributes.len() >= 4 {
        let kind = u16::from_be_bytes([attributes[0], attributes[1]]);
        let size = u16::from_be_bytes([attributes[2], attributes[3]]) as usize;
        let value = attributes.get(4..4 + size)?;
        // XOR-MAPPED-ADDRESS, IPv4.
        if kind == 0x0020 && size == 8 && value[1] == 0x01 {
            let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
            let ip = Ipv4Addr::new(
                value[4] ^ MAGIC[0],
                value[5] ^ MAGIC[1],
                value[6] ^ MAGIC[2],
                value[7] ^ MAGIC[3],
            );
            return Some(SocketAddr::new(IpAddr::V4(ip), port));
        }
        let padded = 4 + size.div_ceil(4) * 4;
        attributes = attributes.get(padded..)?;
    }
    None
}

/// The first usable STUN server of an `ice_servers` list, resolved to IPv4.
pub fn server_from(ice_servers: &Value) -> Option<SocketAddr> {
    let urls = ice_servers
        .as_array()?
        .iter()
        .flat_map(|server| server["urls"].as_array().into_iter().flatten())
        .filter_map(Value::as_str);
    for url in urls {
        let Some(host) = url.strip_prefix("stun:") else {
            continue;
        };
        let host = host.split('?').next().unwrap_or(host);
        let with_port = if host.contains(':') {
            host.to_string()
        } else {
            format!("{host}:3478")
        };
        if let Ok(mut addresses) = with_port.to_socket_addrs() {
            if let Some(address) = addresses.find(SocketAddr::is_ipv4) {
                return Some(address);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_mapped_address() {
        let id = [7u8; 12];
        // 203.0.113.9:40000, with a SOFTWARE attribute in front.
        let mut packet = vec![0x01, 0x01, 0x00, 0x14];
        packet.extend_from_slice(&MAGIC);
        packet.extend_from_slice(&id);
        packet.extend_from_slice(&[0x80, 0x22, 0x00, 0x03, b'a', b'b', b'c', 0x00]);
        packet.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
        packet.extend_from_slice(&(40000u16 ^ 0x2112).to_be_bytes());
        packet.extend_from_slice(&[203 ^ 0x21, 0x12, 113 ^ 0xA4, 9 ^ 0x42]);
        assert_eq!(
            mapped_address(&packet, id),
            Some("203.0.113.9:40000".parse().unwrap())
        );
        assert_eq!(mapped_address(&packet, [8u8; 12]), None);
        assert_eq!(mapped_address(&binding_request(id), id), None);
    }

    #[test]
    fn finds_the_stun_server() {
        let servers = serde_json::json!([
            { "urls": ["turn:127.0.0.1:3478"], "username": "u", "credential": "c" },
            { "urls": ["stun:127.0.0.1:3479"] }
        ]);
        assert_eq!(
            server_from(&servers),
            Some("127.0.0.1:3479".parse().unwrap())
        );
        assert_eq!(server_from(&serde_json::json!([])), None);
    }
}
