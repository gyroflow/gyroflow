// SPDX-License-Identifier: GPL-3.0-or-later
//
// A motion data load that ends early: replaced by the next one, which is no error and leaves nothing of it, or stopped by
// a file its parser can't read, which is one.

use gyroflow_core::{ GyroflowCoreError, StabilizationManager };
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const READINGS: usize = 1000;

fn log() -> Vec<u8> {
    let mut log = String::from("GYROFLOW IMU LOG\nversion,1.3\norientation,XYZ\ntscale,0.001\ngscale,1\nascale,1\nt,gx,gy,gz,ax,ay,az\n");
    for i in 0..READINGS { log += &format!("{i},0.1,0.2,0.3,0,1,0\n"); }
    log.into_bytes()
}

/// An Insta360 file whose footer states a trailer larger than the file
fn damaged() -> Vec<u8> {
    [&[0; 96][..], &u32::MAX.to_le_bytes(), &3u32.to_le_bytes(), b"8db42d694ccc418790edff439fe026bf"].concat()
}

/// A project of a 1 s video, which the motion data is loaded for
fn project() -> StabilizationManager {
    let stab = StabilizationManager::default();
    stab.init_from_video_data(1000.0, 30.0, 30, (1920, 1080));
    stab
}

fn load(stab: &StabilizationManager, name: &str, file: &[u8], cancelled: bool) -> Result<(), GyroflowCoreError> {
    let cancel_flag = Arc::new(AtomicBool::new(cancelled));
    stab.load_gyro_data(&mut std::io::Cursor::new(file), file.len() as u64, name, false, &Default::default(), |_| (), cancel_flag)
}

fn readings(stab: &StabilizationManager) -> usize {
    stab.gyro.read().file_metadata.read().raw_imu.len()
}

#[test]
fn a_replaced_load_is_no_error_and_loads_nothing() {
    let stab = project();
    load(&stab, "replaced.gcsv", &log(), true).unwrap();
    assert_eq!(readings(&stab), 0);
    // Nor does it stand in the way of the same file's next load
    load(&stab, "replaced.gcsv", &log(), false).unwrap();
    assert_eq!(readings(&stab), READINGS);
}

#[test]
fn a_replaced_load_of_a_damaged_file_is_no_error_either() {
    load(&project(), "replaced.insv", &damaged(), true).unwrap();
}

#[test]
fn a_file_its_parser_cant_read_is_an_error() {
    let error = load(&project(), "damaged.insv", &damaged(), false).unwrap_err();
    assert!(error.to_string().contains("Insta360"), "{error}");
}
