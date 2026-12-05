use hidapi::{self, HidDevice, HidError, HidResult};
use serde_derive::{Deserialize, Serialize};
use std::ffi::CString;
use std::{fmt, thread, time};

#[derive(Serialize, Deserialize, Clone)]
pub struct Configs {
    pub configs: Vec<Config>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub device_id: String,
    pub sync_rgb: bool,
    pub channels: Vec<Channel>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Channel {
    pub mode: String,
    pub speed: usize,
}

const VENDOR_IDS: [u16; 1] = [0x0cf2];
const PRODUCT_IDS: [u16; 7] = [0x7750, 0xa100, 0xa101, 0xa102, 0xa103, 0xa104, 0xa105];

fn config_for_device(
    configs: &mut Configs,
    vendor_id: u16,
    product_id: u16,
    serial_number: &str,
) -> Config {
    let device_id = format!("VID:{}/PID:{}/SN:{}", vendor_id, product_id, serial_number);
    // Configs written by upstream 0.3.0 and 0.3.1 end the id in "/PATH:<path>". That path
    // can change between boots, so it is ignored, and such an entry still matches its device.
    let matches = |config: &&Config| match config.device_id.split_once("/PATH:") {
        Some((key, _)) => key == device_id,
        None => config.device_id == device_id,
    };
    if let Some(config) = configs.configs.iter().find(matches) {
        return config.clone();
    }
    let config = Config {
        device_id,
        sync_rgb: false,
        channels: vec![
            Channel {
                mode: "Manual".to_string(),
                speed: 50
            };
            4
        ],
    };
    configs.configs.push(config.clone());
    config
}

#[derive(Debug)]
pub enum SyncError {
    Init(HidError),
    NoSerial(CString),
    Open(CString, HidError),
    Write(String, HidError),
    NoHub,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Init(e) => write!(f, "cannot start HID access: {}", e),
            SyncError::NoSerial(path) => {
                write!(f, "hub at {:?} reports no serial number", path)
            }
            SyncError::Open(path, e) => write!(
                f,
                "cannot open hub at {:?}: {}. Writing to the hub needs root",
                path, e
            ),
            SyncError::Write(device_id, e) => {
                write!(f, "writing to hub {} failed: {}", device_id, e)
            }
            SyncError::NoHub => write!(f, "no Lian Li UNI FAN hub found"),
        }
    }
}

pub fn run(mut existing_configs: Configs) -> Result<Configs, SyncError> {
    let api = hidapi::HidApi::new().map_err(SyncError::Init)?;
    let mut hubs_found = 0;

    for hiddevice in api.device_list() {
        if VENDOR_IDS.contains(&hiddevice.vendor_id())
            && PRODUCT_IDS.contains(&hiddevice.product_id())
        {
            hubs_found += 1;
            let serial_number: &str = hiddevice
                .serial_number()
                .ok_or_else(|| SyncError::NoSerial(hiddevice.path().to_owned()))?;

            let hid: HidDevice = api
                .open_path(hiddevice.path())
                .map_err(|e| SyncError::Open(hiddevice.path().to_owned(), e))?;
            let Config {
                device_id,
                sync_rgb,
                channels,
            } = config_for_device(
                &mut existing_configs,
                hiddevice.vendor_id(),
                hiddevice.product_id(),
                serial_number,
            );

            println!("Found: {:?} at {:?}", device_id, hiddevice.path());

            apply(&hid, hiddevice.product_id(), sync_rgb, &channels)
                .map_err(|e| SyncError::Write(device_id, e))?;
        }
    }

    if hubs_found == 0 {
        return Err(SyncError::NoHub);
    }
    Ok(existing_configs)
}

trait Hub {
    fn write(&self, data: &[u8]) -> HidResult<usize>;

    fn pause(&self, millis: u64) {
        thread::sleep(time::Duration::from_millis(millis));
    }
}

impl Hub for HidDevice {
    fn write(&self, data: &[u8]) -> HidResult<usize> {
        HidDevice::write(self, data)
    }
}

fn apply(hub: &impl Hub, product_id: u16, sync_rgb: bool, channels: &[Channel]) -> HidResult<()> {
    // Send Command to Sync to RGB Header
    let sync_byte: u8 = if sync_rgb { 1 } else { 0 };
    match product_id {
        0xa100 | 0x7750 => hub.write(&[224, 16, 48, sync_byte, 0, 0, 0]), // SL
        0xa101 => hub.write(&[224, 16, 65, sync_byte, 0, 0, 0]),          // AL
        0xa102 => hub.write(&[224, 16, 97, sync_byte, 0, 0, 0]),          // SLI
        0xa103 | 0xa105 => hub.write(&[224, 16, 97, sync_byte, 0, 0, 0]), // SLv2
        0xa104 => hub.write(&[224, 16, 97, sync_byte, 0, 0, 0]),          // ALv2
        _ => hub.write(&[224, 16, 48, sync_byte, 0, 0, 0]),               // SL
    }?;

    // Avoid Race Condition
    hub.pause(200);

    for (x, channel) in channels.iter().enumerate() {
        // Disable Sync to fan header
        let mut channel_byte = 0x10 << x;

        if channel.mode == "PWM" {
            channel_byte |= 0x1 << x;
        }

        match product_id {
            0xa100 | 0x7750 => hub.write(&[224, 16, 49, channel_byte]), // SL
            0xa101 => hub.write(&[224, 16, 66, channel_byte]),          // AL
            0xa102 => hub.write(&[224, 16, 98, channel_byte]),          // SLI
            0xa103 | 0xa105 => hub.write(&[224, 16, 98, channel_byte]), // SLv2
            0xa104 => hub.write(&[224, 16, 98, channel_byte]),          // ALv2
            _ => hub.write(&[224, 16, 49, channel_byte]),               // SL
        }?;

        // Avoid Race Condition
        hub.pause(200);

        // Set Channel Speed
        if channel.mode == "Manual" {
            let mut speed = channel.speed as f64;
            if speed > 100.0 {
                speed = 100.0
            }

            let speed_800_1900: u8 = ((800.0 + (11.0 * speed)) as usize / 19).try_into().unwrap();
            let speed_250_2000: u8 = ((250.0 + (17.5 * speed)) as usize / 20).try_into().unwrap();
            let speed_200_2100: u8 = ((200.0 + (19.0 * speed)) as usize / 21).try_into().unwrap();

            match product_id {
                0xa100 | 0x7750 => {
                    hub.write(&[224, (x + 32).try_into().unwrap(), 0, speed_800_1900])
                } // SL
                0xa101 => hub.write(&[224, (x + 32).try_into().unwrap(), 0, speed_800_1900]), // AL
                0xa102 => hub.write(&[224, (x + 32).try_into().unwrap(), 0, speed_200_2100]), // SLI
                0xa103 | 0xa105 => {
                    hub.write(&[224, (x + 32).try_into().unwrap(), 0, speed_250_2000])
                } // SLv2
                0xa104 => hub.write(&[224, (x + 32).try_into().unwrap(), 0, speed_250_2000]), // ALv2
                _ => hub.write(&[224, (x + 32).try_into().unwrap(), 0, speed_800_1900]),      // SL
            }?;

            // Avoid Race Condition
            hub.pause(100);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeHub {
        writes: RefCell<Vec<Vec<u8>>>,
        failing_write: Option<usize>,
    }

    impl FakeHub {
        fn new(failing_write: Option<usize>) -> FakeHub {
            FakeHub {
                writes: RefCell::new(Vec::new()),
                failing_write,
            }
        }
    }

    impl Hub for FakeHub {
        fn write(&self, data: &[u8]) -> HidResult<usize> {
            let mut writes = self.writes.borrow_mut();
            writes.push(data.to_vec());
            if Some(writes.len()) == self.failing_write {
                return Err(HidError::HidApiError {
                    message: "fake write failure".to_string(),
                });
            }
            Ok(data.len())
        }

        fn pause(&self, _: u64) {}
    }

    fn channels(modes: [&str; 4]) -> Vec<Channel> {
        modes
            .iter()
            .map(|mode| Channel {
                mode: mode.to_string(),
                speed: 50,
            })
            .collect()
    }

    #[test]
    fn apply_sends_sl_infinity_channel_commands() {
        let hub = FakeHub::new(None);

        apply(
            &hub,
            0xa102,
            false,
            &channels(["PWM", "PWM", "PWM", "Manual"]),
        )
        .unwrap();

        assert_eq!(
            *hub.writes.borrow(),
            [
                vec![224, 16, 97, 0, 0, 0, 0],
                vec![224, 16, 98, 0x11],
                vec![224, 16, 98, 0x22],
                vec![224, 16, 98, 0x44],
                vec![224, 16, 98, 0x80],
                vec![224, 35, 0, 54],
            ]
        );
    }

    #[test]
    fn apply_stops_at_a_failed_write_and_reports_it() {
        let hub = FakeHub::new(Some(3));

        let result = apply(&hub, 0xa102, false, &channels(["PWM"; 4]));

        assert!(result.is_err());
        assert_eq!(hub.writes.borrow().len(), 3);
    }

    const VID: u16 = 3314;
    const PID: u16 = 41218;
    const SN: &str = "6243168001";

    fn pwm_config(device_id: &str) -> Config {
        Config {
            device_id: device_id.to_string(),
            sync_rgb: false,
            channels: vec![
                Channel {
                    mode: "PWM".to_string(),
                    speed: 50
                };
                4
            ],
        }
    }

    fn modes(config: &Config) -> Vec<&str> {
        config
            .channels
            .iter()
            .map(|channel| channel.mode.as_str())
            .collect()
    }

    #[test]
    fn matches_entry_keyed_on_vid_pid_sn() {
        let mut configs = Configs {
            configs: vec![pwm_config("VID:3314/PID:41218/SN:6243168001")],
        };

        let config = config_for_device(&mut configs, VID, PID, SN);

        assert_eq!(modes(&config), ["PWM"; 4]);
        assert_eq!(configs.configs.len(), 1);
    }

    #[test]
    fn matches_legacy_entry_whose_path_is_stale() {
        let mut configs = Configs {
            configs: vec![pwm_config(
                "VID:3314/PID:41218/SN:6243168001/PATH:/dev/hidraw5",
            )],
        };

        let config = config_for_device(&mut configs, VID, PID, SN);

        assert_eq!(modes(&config), ["PWM"; 4]);
        assert_eq!(configs.configs.len(), 1);
    }

    #[test]
    fn adds_manual_default_keyed_without_path_for_unknown_device() {
        let mut configs = Configs {
            configs: vec![pwm_config(
                "VID:3314/PID:41218/SN:9999999999/PATH:/dev/hidraw2",
            )],
        };

        let config = config_for_device(&mut configs, VID, PID, SN);

        assert_eq!(config.device_id, "VID:3314/PID:41218/SN:6243168001");
        assert_eq!(modes(&config), ["Manual"; 4]);
        assert!(config.channels.iter().all(|channel| channel.speed == 50));
        assert_eq!(configs.configs.len(), 2);
        assert_eq!(configs.configs[1].device_id, config.device_id);
    }

    #[test]
    fn does_not_match_serial_that_extends_the_devices_serial() {
        let mut configs = Configs {
            configs: vec![pwm_config("VID:3314/PID:41218/SN:62431680012")],
        };

        let config = config_for_device(&mut configs, VID, PID, SN);

        assert_eq!(modes(&config), ["Manual"; 4]);
        assert_eq!(configs.configs.len(), 2);
    }
}
