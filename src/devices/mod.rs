use hidapi::{self, HidDevice};
use serde_derive::{Deserialize, Serialize};
use std::{thread, time};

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
    // Configs written by 0.3.1 and earlier end the id in "/PATH:<path>". That path can
    // change between boots, so it is ignored, and such an entry still matches its device.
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

pub fn run(mut existing_configs: Configs) -> Configs {
    // Get All Devices
    let api = match hidapi::HidApi::new() {
        Ok(api) => api,
        Err(_) => panic!("Could not find any controllers"),
    };

    for hiddevice in api.device_list() {
        if VENDOR_IDS.contains(&hiddevice.vendor_id())
            && PRODUCT_IDS.contains(&hiddevice.product_id())
        {
            let serial_number: &str = match hiddevice.serial_number() {
                Some(sn) => sn,
                None => {
                    println!("Serial number not available for device {:?}", hiddevice);
                    continue;
                }
            };

            let hid: HidDevice = match api.open_path(hiddevice.path()) {
                Ok(hid) => hid,
                Err(_) => {
                    println!("Please run uni-sync with elevated permissions.");
                    std::process::exit(0);
                }
            };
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

            // Send Command to Sync to RGB Header
            let sync_byte: u8 = if sync_rgb { 1 } else { 0 };
            let _ = match &hiddevice.product_id() {
                0xa100 | 0x7750 => hid.write(&[224, 16, 48, sync_byte, 0, 0, 0]), // SL
                0xa101 => hid.write(&[224, 16, 65, sync_byte, 0, 0, 0]),          // AL
                0xa102 => hid.write(&[224, 16, 97, sync_byte, 0, 0, 0]),          // SLI
                0xa103 | 0xa105 => hid.write(&[224, 16, 97, sync_byte, 0, 0, 0]), // SLv2
                0xa104 => hid.write(&[224, 16, 97, sync_byte, 0, 0, 0]),          // ALv2
                _ => hid.write(&[224, 16, 48, sync_byte, 0, 0, 0]),               // SL
            };

            // Avoid Race Condition
            thread::sleep(time::Duration::from_millis(200));

            for x in 0..channels.len() {
                // Disable Sync to fan header
                let mut channel_byte = 0x10 << x;

                if channels[x].mode == "PWM" {
                    channel_byte = channel_byte | 0x1 << x;
                }

                let _ = match &hiddevice.product_id() {
                    0xa100 | 0x7750 => hid.write(&[224, 16, 49, channel_byte]), // SL
                    0xa101 => hid.write(&[224, 16, 66, channel_byte]),          // AL
                    0xa102 => hid.write(&[224, 16, 98, channel_byte]),          // SLI
                    0xa103 | 0xa105 => hid.write(&[224, 16, 98, channel_byte]), // SLv2
                    0xa104 => hid.write(&[224, 16, 98, channel_byte]),          // ALv2
                    _ => hid.write(&[224, 16, 49, channel_byte]),               // SL
                };

                // Avoid Race Condition
                thread::sleep(time::Duration::from_millis(200));

                // Set Channel Speed
                if channels[x].mode == "Manual" {
                    let mut speed = channels[x].speed as f64;
                    if speed > 100.0 {
                        speed = 100.0
                    }

                    let speed_800_1900: u8 =
                        ((800.0 + (11.0 * speed)) as usize / 19).try_into().unwrap();
                    let speed_250_2000: u8 =
                        ((250.0 + (17.5 * speed)) as usize / 20).try_into().unwrap();
                    let speed_200_2100: u8 =
                        ((200.0 + (19.0 * speed)) as usize / 21).try_into().unwrap();

                    let _ = match &hiddevice.product_id() {
                        0xa100 | 0x7750 => {
                            hid.write(&[224, (x + 32).try_into().unwrap(), 0, speed_800_1900])
                        } // SL
                        0xa101 => {
                            hid.write(&[224, (x + 32).try_into().unwrap(), 0, speed_800_1900])
                        } // AL
                        0xa102 => {
                            hid.write(&[224, (x + 32).try_into().unwrap(), 0, speed_200_2100])
                        } // SLI
                        0xa103 | 0xa105 => {
                            hid.write(&[224, (x + 32).try_into().unwrap(), 0, speed_250_2000])
                        } // SLv2
                        0xa104 => {
                            hid.write(&[224, (x + 32).try_into().unwrap(), 0, speed_250_2000])
                        } // ALv2
                        _ => hid.write(&[224, (x + 32).try_into().unwrap(), 0, speed_800_1900]), // SL
                    };

                    // Avoid Race Condition
                    thread::sleep(time::Duration::from_millis(100));
                }
            }
        }
    }

    return existing_configs;
}

#[cfg(test)]
mod tests {
    use super::*;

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
