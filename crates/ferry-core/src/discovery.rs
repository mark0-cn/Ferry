use crate::device::DeviceInfo;
use crate::protocol::SERVICE_TYPE;
use crate::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

/// Wraps the mDNS daemon for advertising this device and discovering peers.
pub struct Discovery {
    daemon: ServiceDaemon,
}

impl Discovery {
    pub fn new() -> Result<Self> {
        Ok(Self {
            daemon: ServiceDaemon::new()?,
        })
    }

    /// Advertise this device on the LAN; addresses are auto-detected.
    pub fn register(&self, device: &DeviceInfo, port: u16) -> Result<()> {
        let instance = device.id.short();
        let host = format!("{instance}.local.");
        let id = device.id.to_string();
        let properties = [("id", id.as_str()), ("name", device.name.as_str())];

        let service =
            ServiceInfo::new(SERVICE_TYPE, &instance, &host, "", port, &properties[..])?
                .enable_addr_auto();
        self.daemon.register(service)?;
        Ok(())
    }

    /// Browse for other Ferry devices; events arrive on the returned receiver.
    pub fn browse(&self) -> Result<flume::Receiver<ServiceEvent>> {
        Ok(self.daemon.browse(SERVICE_TYPE)?)
    }
}
