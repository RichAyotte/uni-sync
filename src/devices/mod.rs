use hidapi::{self, DeviceInfo, HidDevice, HidError, HidResult};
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

const VENDOR_ID: u16 = 0x0cf2;

// The product IDs, command bytes and speed ranges come from reverse engineering the hubs'
// HID protocol. liquidctl documents it in docs/developer/protocol/lianli_uni.md of its
// repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HubModel {
    Sl,
    Al,
    SlInfinity,
    SlV2,
    AlV2,
}

impl HubModel {
    fn from_product_id(product_id: u16) -> Option<HubModel> {
        match product_id {
            0x7750 | 0xa100 => Some(HubModel::Sl),
            0xa101 => Some(HubModel::Al),
            0xa102 => Some(HubModel::SlInfinity),
            0xa103 | 0xa105 => Some(HubModel::SlV2),
            0xa104 => Some(HubModel::AlV2),
            _ => None,
        }
    }

    fn rgb_sync_command(self) -> u8 {
        match self {
            HubModel::Sl => 48,
            HubModel::Al => 65,
            HubModel::SlInfinity | HubModel::SlV2 | HubModel::AlV2 => 97,
        }
    }

    fn pwm_sync_command(self) -> u8 {
        match self {
            HubModel::Sl => 49,
            HubModel::Al => 66,
            HubModel::SlInfinity | HubModel::SlV2 | HubModel::AlV2 => 98,
        }
    }

    /// Maps 0–100 % linearly onto the model's fan RPM range, and gives that RPM as a
    /// percentage of the range's top. Percentages above 100 are treated as 100.
    ///
    /// liquidctl's protocol document gives the SL-Infinity the 250–2000 RPM range and the v2
    /// models 200–2100, the reverse of what is sent here.
    fn speed_byte(self, percent: u8) -> u8 {
        let percent = u16::from(percent.min(100));
        let byte = match self {
            // 800–1900 RPM
            HubModel::Sl | HubModel::Al => (800 + 11 * percent) / 19,
            // 200–2100 RPM
            HubModel::SlInfinity => (200 + 19 * percent) / 21,
            // 250–2000 RPM, in steps of 17.5 RPM, scaled by 2 to stay in integers
            HubModel::SlV2 | HubModel::AlV2 => (500 + 35 * percent) / 40,
        };
        u8::try_from(byte).expect("each range's top is 100, and percent is at most 100")
    }

    /// Where channel 1's RPM starts in the input report, counting the report ID as byte 0.
    fn rpm_offset(self) -> usize {
        match self {
            HubModel::Sl | HubModel::Al | HubModel::SlInfinity => 1,
            HubModel::SlV2 | HubModel::AlV2 => 2,
        }
    }
}

fn device_id(vendor_id: u16, product_id: u16, serial_number: &str) -> String {
    format!("VID:{vendor_id}/PID:{product_id}/SN:{serial_number}")
}

fn config_for_device(
    configs: &mut Configs,
    vendor_id: u16,
    product_id: u16,
    serial_number: &str,
) -> Config {
    let device_id = device_id(vendor_id, product_id, serial_number);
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
    Read(String, ReadError),
    NoHub,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Init(e) => write!(f, "cannot start HID access: {e}"),
            SyncError::NoSerial(path) => {
                write!(f, "hub at {path:?} reports no serial number")
            }
            SyncError::Open(path, e) => write!(
                f,
                "cannot open hub at {path:?}: {e}. Writing to the hub needs root"
            ),
            // A hub id ends in the serial number the USB device reports about itself.
            // escape_debug is what keeps a control character in it, such as a terminal
            // escape sequence, from reaching the terminal or the journal.
            SyncError::Write(device_id, e) => {
                let device_id = device_id.escape_debug();
                write!(f, "writing to hub {device_id} failed: {e}")
            }
            SyncError::Read(device_id, e) => {
                let device_id = device_id.escape_debug();
                write!(f, "reading fan speeds from hub {device_id} failed: {e}")
            }
            SyncError::NoHub => write!(f, "no Lian Li UNI FAN hub found"),
        }
    }
}

/// Opens each connected hub in turn and hands it to `visit`, stopping at the first error.
fn for_each_hub(
    mut visit: impl FnMut(&HidDevice, HubModel, &DeviceInfo, &str) -> Result<(), SyncError>,
) -> Result<(), SyncError> {
    let api = hidapi::HidApi::new().map_err(SyncError::Init)?;
    let mut hubs_found = 0;

    for hiddevice in api.device_list() {
        if hiddevice.vendor_id() != VENDOR_ID {
            continue;
        }
        if let Some(model) = HubModel::from_product_id(hiddevice.product_id()) {
            hubs_found += 1;
            let serial_number: &str = hiddevice
                .serial_number()
                .ok_or_else(|| SyncError::NoSerial(hiddevice.path().to_owned()))?;

            let hid: HidDevice = api
                .open_path(hiddevice.path())
                .map_err(|e| SyncError::Open(hiddevice.path().to_owned(), e))?;
            visit(&hid, model, hiddevice, serial_number)?;
        }
    }

    if hubs_found == 0 {
        return Err(SyncError::NoHub);
    }
    Ok(())
}

pub fn run(mut existing_configs: Configs) -> Result<Configs, SyncError> {
    for_each_hub(|hid, model, hiddevice, serial_number| {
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

        apply(hid, model, sync_rgb, &channels).map_err(|e| SyncError::Write(device_id, e))
    })?;
    Ok(existing_configs)
}

/// Prints each connected hub's fan RPM, one line per hub.
pub fn status() -> Result<(), SyncError> {
    for_each_hub(|hid, model, hiddevice, serial_number| {
        let device_id = device_id(hiddevice.vendor_id(), hiddevice.product_id(), serial_number);
        let rpms = read_rpms(hid, model).map_err(|e| SyncError::Read(device_id.clone(), e))?;
        println!("{}", status_line(&device_id, rpms));
        Ok(())
    })
}

fn status_line(device_id: &str, rpms: [u16; 4]) -> String {
    let channels: Vec<String> = (1..)
        .zip(rpms)
        .map(|(channel, rpm)| format!("channel {channel} {rpm} RPM"))
        .collect();
    // escape_debug keeps a control character in the device-reported serial number from
    // reaching the terminal.
    format!("{}: {}", device_id.escape_debug(), channels.join(", "))
}

trait Hub {
    fn write(&self, data: &[u8]) -> HidResult<usize>;

    fn send_feature_report(&self, data: &[u8]) -> HidResult<()>;

    fn get_input_report(&self, report: &mut [u8]) -> HidResult<usize>;

    fn pause(&self, millis: u64) {
        thread::sleep(time::Duration::from_millis(millis));
    }
}

impl Hub for HidDevice {
    fn write(&self, data: &[u8]) -> HidResult<usize> {
        HidDevice::write(self, data)
    }

    fn send_feature_report(&self, data: &[u8]) -> HidResult<()> {
        HidDevice::send_feature_report(self, data)
    }

    fn get_input_report(&self, report: &mut [u8]) -> HidResult<usize> {
        HidDevice::get_input_report(self, report)
    }
}

#[derive(Debug)]
pub enum ReadError {
    Hid(HidError),
    ShortReport { read: usize, needed: usize },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Hid(e) => write!(f, "{e}"),
            ReadError::ShortReport { read, needed } => write!(
                f,
                "the hub's RPM report is {read} bytes long, and four channels need {needed}"
            ),
        }
    }
}

// The 20 ms between the request and the read, and the 65-byte buffer, are what
// github.com/sgtaziz/lian-li-linux uses for these hubs: CMD_DELAY in
// crates/lianli-devices/src/ene6k77/mod.rs and read_input in
// crates/lianli-devices/src/ene6k77/controller.rs.
const RPM_REPLY_DELAY_MILLIS: u64 = 20;
const INPUT_REPORT_LEN: usize = 65;

fn read_rpms(hub: &impl Hub, model: HubModel) -> Result<[u16; 4], ReadError> {
    hub.send_feature_report(&[224, 0x50, 0])
        .map_err(ReadError::Hid)?;
    hub.pause(RPM_REPLY_DELAY_MILLIS);

    let mut report = [0; INPUT_REPORT_LEN];
    report[0] = 224;
    let read = hub.get_input_report(&mut report).map_err(ReadError::Hid)?;

    let start = model.rpm_offset();
    let needed = start + 8;
    if read < needed {
        return Err(ReadError::ShortReport { read, needed });
    }
    let (pairs, _) = report[start..needed].as_chunks::<2>();
    let mut rpms = [0; 4];
    for (rpm, pair) in rpms.iter_mut().zip(pairs) {
        *rpm = u16::from_be_bytes(*pair);
    }
    Ok(rpms)
}

fn apply(hub: &impl Hub, model: HubModel, sync_rgb: bool, channels: &[Channel]) -> HidResult<()> {
    hub.write(&[
        224,
        16,
        model.rgb_sync_command(),
        u8::from(sync_rgb),
        0,
        0,
        0,
    ])?;

    // Avoid Race Condition
    hub.pause(200);

    for (x, channel) in (0u8..).zip(channels) {
        // Disable Sync to fan header
        let mut channel_byte = 0x10 << x;

        if channel.mode == "PWM" {
            channel_byte |= 0x1 << x;
        }

        hub.write(&[224, 16, model.pwm_sync_command(), channel_byte])?;

        // Avoid Race Condition
        hub.pause(200);

        if channel.mode == "Manual" {
            let percent = u8::try_from(channel.speed).unwrap_or(u8::MAX);
            hub.write(&[224, x + 32, 0, model.speed_byte(percent)])?;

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
        feature_reports: RefCell<Vec<Vec<u8>>>,
        input_report: Vec<u8>,
    }

    impl FakeHub {
        fn new(failing_write: Option<usize>) -> FakeHub {
            FakeHub {
                writes: RefCell::new(Vec::new()),
                failing_write,
                feature_reports: RefCell::new(Vec::new()),
                input_report: Vec::new(),
            }
        }

        fn with_input_report(input_report: &[u8]) -> FakeHub {
            FakeHub {
                input_report: input_report.to_vec(),
                ..FakeHub::new(None)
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

        fn send_feature_report(&self, data: &[u8]) -> HidResult<()> {
            self.feature_reports.borrow_mut().push(data.to_vec());
            Ok(())
        }

        fn get_input_report(&self, report: &mut [u8]) -> HidResult<usize> {
            if report[0] != 224 {
                return Err(HidError::HidApiError {
                    message: format!("fake hub has no input report {}", report[0]),
                });
            }
            report[..self.input_report.len()].copy_from_slice(&self.input_report);
            Ok(self.input_report.len())
        }

        fn pause(&self, _: u64) {}
    }

    const ID_WITH_ESCAPE: &str = "VID:3314/PID:41218/SN:\u{1b}[2J";

    #[test]
    fn errors_escape_control_characters_in_the_hub_id() {
        let write = SyncError::Write(
            ID_WITH_ESCAPE.to_string(),
            HidError::HidApiError {
                message: "fake write failure".to_string(),
            },
        );
        let read = SyncError::Read(
            ID_WITH_ESCAPE.to_string(),
            ReadError::ShortReport { read: 1, needed: 9 },
        );

        for message in [write.to_string(), read.to_string()] {
            assert!(!message.contains('\u{1b}'), "{message:?}");
            assert!(message.contains(r"SN:\u{1b}[2J"), "{message:?}");
        }
    }

    #[test]
    fn status_line_escapes_control_characters_in_the_hub_id() {
        assert_eq!(
            status_line(ID_WITH_ESCAPE, [1234, 0, 975, 0]),
            r"VID:3314/PID:41218/SN:\u{1b}[2J: channel 1 1234 RPM, channel 2 0 RPM, channel 3 975 RPM, channel 4 0 RPM"
        );
    }

    const RPMS: [u16; 4] = [1234, 1500, 0, 2000];
    const RPM_BYTES: [u8; 8] = [0x04, 0xd2, 0x05, 0xdc, 0x00, 0x00, 0x07, 0xd0];

    #[test]
    fn read_rpms_requests_then_decodes_the_report() {
        for model in [HubModel::Sl, HubModel::Al, HubModel::SlInfinity] {
            let hub = FakeHub::with_input_report(&[&[224][..], &RPM_BYTES].concat());

            assert_eq!(read_rpms(&hub, model).unwrap(), RPMS, "{model:?}");
            assert_eq!(*hub.feature_reports.borrow(), [vec![224, 0x50, 0]]);
        }
    }

    #[test]
    fn read_rpms_skips_the_byte_before_v2_rpms() {
        for model in [HubModel::SlV2, HubModel::AlV2] {
            let hub = FakeHub::with_input_report(&[&[224, 0xff][..], &RPM_BYTES].concat());

            assert_eq!(read_rpms(&hub, model).unwrap(), RPMS, "{model:?}");
        }
    }

    #[test]
    fn read_rpms_refuses_a_report_too_short_for_four_channels() {
        for (model, report_len) in [(HubModel::SlInfinity, 8), (HubModel::SlV2, 9)] {
            let hub = FakeHub::with_input_report(&[224; 10][..report_len]);

            let result = read_rpms(&hub, model);

            assert!(
                matches!(
                    result,
                    Err(ReadError::ShortReport { read, needed })
                        if read == report_len && needed == report_len + 1
                ),
                "{model:?}: {result:?}"
            );
        }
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
            HubModel::SlInfinity,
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

    const ALL_PRODUCT_IDS: [u16; 7] = [0x7750, 0xa100, 0xa101, 0xa102, 0xa103, 0xa104, 0xa105];

    fn writes_for(product_id: u16, channels: &[Channel]) -> Vec<Vec<u8>> {
        let hub = FakeHub::new(None);
        apply(
            &hub,
            HubModel::from_product_id(product_id).unwrap(),
            true,
            channels,
        )
        .unwrap();
        hub.writes.into_inner()
    }

    #[test]
    fn apply_sends_each_models_sync_and_channel_commands() {
        for product_id in ALL_PRODUCT_IDS {
            let (sync_command, channel_command) = match product_id {
                0x7750 | 0xa100 => (48, 49),
                0xa101 => (65, 66),
                _ => (97, 98),
            };

            let writes = writes_for(product_id, &channels(["PWM"; 4]));

            assert_eq!(writes[0], [224, 16, sync_command, 1, 0, 0, 0]);
            assert_eq!(writes[1], [224, 16, channel_command, 0x11]);
            assert_eq!(writes[4], [224, 16, channel_command, 0x88]);
        }
    }

    #[test]
    fn manual_speed_maps_percent_onto_each_models_range() {
        let speeds = [0, 1, 50, 99, 100, 101, usize::MAX];
        let models: [(&[u16], [u8; 7]); 3] = [
            (&[0x7750, 0xa100, 0xa101], [42, 42, 71, 99, 100, 100, 100]),
            (&[0xa102], [9, 10, 54, 99, 100, 100, 100]),
            (&[0xa103, 0xa104, 0xa105], [12, 13, 56, 99, 100, 100, 100]),
        ];

        for (product_ids, expected_bytes) in models {
            for &product_id in product_ids {
                for (speed, expected) in speeds.into_iter().zip(expected_bytes) {
                    let mut channels = channels(["PWM"; 4]);
                    channels[3] = Channel {
                        mode: "Manual".to_string(),
                        speed,
                    };

                    let writes = writes_for(product_id, &channels);

                    assert_eq!(
                        writes.last().unwrap(),
                        &[224, 35, 0, expected],
                        "product {product_id:#06x} at speed {speed}"
                    );
                }
            }
        }
    }

    #[test]
    fn apply_stops_at_a_failed_write_and_reports_it() {
        let hub = FakeHub::new(Some(3));

        let result = apply(&hub, HubModel::SlInfinity, false, &channels(["PWM"; 4]));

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
