//! Stable device fingerprints.

use std::collections::HashMap;

/// Raw identifying data of one connected device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct DeviceKey {
    pub name: String,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub serial: Option<String>,
    /// USB topology, e.g. "1-2.3".
    pub port_path: Option<String>,
    /// Bluetooth MAC address.
    pub bt_address: Option<String>,
}

/// The fingerprint stored in a show file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Fingerprint {
    Serial {
        vid: u16,
        pid: u16,
        serial: String,
    },
    Port {
        vid: u16,
        pid: u16,
        port_path: String,
    },
    Bluetooth {
        address: String,
    },
    /// Last resort when the platform gives nothing better.
    Name {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Unique(Fingerprint),
    /// Several devices share every available attribute; the user must pick.
    Ambiguous,
}

/// Builds fingerprints for all connected devices at once, because whether a
/// serial or a name is good enough depends on the other devices.
pub fn resolve(devices: &[DeviceKey]) -> Vec<Resolution> {
    let mut serial_count: HashMap<(u16, u16, &str), usize> = HashMap::new();
    let mut name_count: HashMap<&str, usize> = HashMap::new();
    for d in devices {
        if let (Some(v), Some(p), Some(s)) = (d.vendor_id, d.product_id, d.serial.as_deref()) {
            *serial_count.entry((v, p, s)).or_default() += 1;
        }
        *name_count.entry(d.name.as_str()).or_default() += 1;
    }

    devices
        .iter()
        .map(|d| {
            if let Some(addr) = &d.bt_address {
                return Resolution::Unique(Fingerprint::Bluetooth {
                    address: addr.clone(),
                });
            }
            if let (Some(vid), Some(pid)) = (d.vendor_id, d.product_id) {
                if let Some(serial) = d.serial.as_deref() {
                    if serial_count[&(vid, pid, serial)] == 1 {
                        return Resolution::Unique(Fingerprint::Serial {
                            vid,
                            pid,
                            serial: serial.to_string(),
                        });
                    }
                }
                if let Some(port) = &d.port_path {
                    return Resolution::Unique(Fingerprint::Port {
                        vid,
                        pid,
                        port_path: port.clone(),
                    });
                }
            }
            if name_count[d.name.as_str()] == 1 {
                Resolution::Unique(Fingerprint::Name {
                    name: d.name.clone(),
                })
            } else {
                Resolution::Ambiguous
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(name: &str, serial: Option<&str>, port: Option<&str>) -> DeviceKey {
        DeviceKey {
            name: name.into(),
            vendor_id: Some(0x1235),
            product_id: Some(0x8210),
            serial: serial.map(Into::into),
            port_path: port.map(Into::into),
            bt_address: None,
        }
    }

    #[test]
    fn unique_serials_win() {
        let r = resolve(&[
            usb("Scarlett 2i2", Some("A1"), Some("1-1")),
            usb("Scarlett 2i2", Some("B2"), Some("1-2")),
        ]);
        assert!(
            matches!(&r[0], Resolution::Unique(Fingerprint::Serial { serial, .. }) if serial == "A1")
        );
        assert!(
            matches!(&r[1], Resolution::Unique(Fingerprint::Serial { serial, .. }) if serial == "B2")
        );
    }

    #[test]
    fn duplicate_serials_fall_back_to_port() {
        let r = resolve(&[
            usb("USB Mic", Some("0001"), Some("1-1")),
            usb("USB Mic", Some("0001"), Some("1-3")),
        ]);
        assert!(
            matches!(&r[0], Resolution::Unique(Fingerprint::Port { port_path, .. }) if port_path == "1-1")
        );
        assert!(
            matches!(&r[1], Resolution::Unique(Fingerprint::Port { port_path, .. }) if port_path == "1-3")
        );
    }

    #[test]
    fn identical_devices_without_data_are_ambiguous() {
        let r = resolve(&[usb("USB Mic", None, None), usb("USB Mic", None, None)]);
        assert_eq!(r, vec![Resolution::Ambiguous, Resolution::Ambiguous]);
    }

    #[test]
    fn single_device_without_data_uses_name() {
        let r = resolve(&[DeviceKey {
            name: "Built-in Microphone".into(),
            ..Default::default()
        }]);
        assert!(matches!(
            &r[0],
            Resolution::Unique(Fingerprint::Name { .. })
        ));
    }
}
