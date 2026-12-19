//! Drives the plugin through its CLAP entry point, as a host would.
use clap_sys::{audio_buffer::*, events::*, ext::latency::*, ext::state::*, factory::plugin_factory::*, host::*, process::*, stream::*, version::CLAP_VERSION};
use std::ffi::{c_char, c_void};
use std::ptr::{null, null_mut};

unsafe extern "C" fn no_ext(_: *const clap_host, _: *const c_char) -> *const c_void { null() }
unsafe extern "C" fn ignore(_: *const clap_host) {}
unsafe extern "C" fn no_events(_: *const clap_input_events) -> u32 { 0 }
unsafe extern "C" fn no_event(_: *const clap_input_events, _: u32) -> *const clap_event_header { null() }
unsafe extern "C" fn drop_event(_: *const clap_output_events, _: *const clap_event_header) -> bool { true }
unsafe extern "C" fn write(s: *const clap_ostream, b: *const c_void, n: u64) -> i64 {
    let v = &mut *((*s).ctx as *mut Vec<u8>);
    v.extend_from_slice(std::slice::from_raw_parts(b as *const u8, n as usize));
    n as i64
}
unsafe extern "C" fn read(s: *const clap_istream, b: *mut c_void, n: u64) -> i64 {
    let v = &mut *((*s).ctx as *mut Vec<u8>);
    let n = v.len().min(n as usize);
    std::ptr::copy_nonoverlapping(v.as_ptr(), b as *mut u8, n);
    v.drain(..n);
    n as i64
}

#[test]
fn a_clap_host_can_load_run_and_restore_it() {
    unsafe {
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: null_mut(),
            name: c"test".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"1".as_ptr(),
            get_extension: Some(no_ext),
            request_restart: Some(ignore),
            request_process: Some(ignore),
            request_callback: Some(ignore),
        };
        let entry = &voiceclean_plugin::clap_entry;
        assert!(entry.init.unwrap()(c"".as_ptr()));
        let factory = entry.get_factory.unwrap()(CLAP_PLUGIN_FACTORY_ID.as_ptr()) as *const clap_plugin_factory;
        assert_eq!((*factory).get_plugin_count.unwrap()(factory), 1);
        let id = (*(*factory).get_plugin_descriptor.unwrap()(factory, 0)).id;
        let p = (*factory).create_plugin.unwrap()(factory, &host, id);
        assert!((*p).init.unwrap()(p));
        assert!((*p).activate.unwrap()(p, 48_000.0, 1, 512));
        let latency = (*p).get_extension.unwrap()(p, CLAP_EXT_LATENCY.as_ptr()) as *const clap_plugin_latency;
        assert_eq!((*latency).get.unwrap()(p), 2048);
        assert!((*p).start_processing.unwrap()(p));

        let in_events = clap_input_events { ctx: null_mut(), size: Some(no_events), get: Some(no_event) };
        let out_events = clap_output_events { ctx: null_mut(), try_push: Some(drop_event) };
        let mut seed = 1u32;
        let (mut before, mut after) = (0f32, 0f32);
        for block in 0..400 {
            let noise: Vec<f32> = (0..512)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed as f32 / u32::MAX as f32 - 0.5) * 0.02
                })
                .collect();
            let (mut a, mut b) = ([noise.clone(), noise.clone()], [vec![0f32; 512], vec![0f32; 512]]);
            let mut pa = a.each_mut().map(|c| c.as_mut_ptr());
            let mut pb = b.each_mut().map(|c| c.as_mut_ptr());
            let buffer = |p: &mut [*mut f32; 2]| clap_audio_buffer {
                data32: p.as_mut_ptr(), data64: null_mut(), channel_count: 2, latency: 0, constant_mask: 0,
            };
            let (input, mut output) = (buffer(&mut pa), buffer(&mut pb));
            let process = clap_process {
                steady_time: -1, frames_count: 512, transport: null(),
                audio_inputs: &input, audio_outputs: &mut output,
                audio_inputs_count: 1, audio_outputs_count: 1,
                in_events: &in_events, out_events: &out_events,
            };
            assert_ne!((*p).process.unwrap()(p, &process), CLAP_PROCESS_ERROR);
            assert!(b[0].iter().all(|v| v.is_finite()) && b[0] == b[1]);
            if block >= 200 {
                before += noise.iter().map(|v| v * v).sum::<f32>();
                after += b[0].iter().map(|v| v * v).sum::<f32>();
            }
        }
        // Default noise reduction is 15 dB.
        let drop = 10.0 * (before / after).log10();
        assert!(drop > 10.0, "{drop}");

        let state = (*p).get_extension.unwrap()(p, CLAP_EXT_STATE.as_ptr()) as *const clap_plugin_state;
        let mut saved: Vec<u8> = vec![];
        let out = clap_ostream { ctx: &mut saved as *mut _ as *mut c_void, write: Some(write) };
        assert!((*state).save.unwrap()(p, &out) && !saved.is_empty());
        let input = clap_istream { ctx: &mut saved as *mut _ as *mut c_void, read: Some(read) };
        assert!((*state).load.unwrap()(p, &input));

        (*p).stop_processing.unwrap()(p);
        (*p).deactivate.unwrap()(p);
        (*p).destroy.unwrap()(p);
        entry.deinit.unwrap()();
    }
}
