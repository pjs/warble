// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Linux doesn't start a program if one of its libraries is missing, even if the program could do without. This loads some
//! of them when they are first used, so that without PipeWire, for example, only sharing the screen is missing.
//!
//! The functions below have the names of the real ones, so the linker takes these. The first call of each looks for the
//! real one and the calls after it go straight there. Where there is none, the call fails the way that the crate behind it
//! understands.
//!
//! If a crate starts to use a function that isn't listed, the program needs the library from the start again. Packing stops
//! then, and the function has to be added here.

#![cfg(target_os = "linux")]

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;

/// A library that Warble can do without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lib {
    /// The sound cards, where no sound server runs.
    Alsa = 0,
    /// Screens and the sound of other programs, for sharing them.
    PipeWire = 1,
    /// Asks the system to let the sound go first.
    DBus = 2,
    /// Finds controllers.
    Udev = 3,
}

const FILES: [&CStr; 4] = [c"libasound.so.2", c"libpipewire-0.3.so.0", c"libdbus-1.so.3", c"libudev.so.1"];

/// Whether this computer has the library. It is loaded for that.
pub fn has(lib: Lib) -> bool {
    #[cfg(target_arch = "x86_64")]
    // The linker takes the functions below only if something here needs them.
    std::hint::black_box(&raw const calls::warble_late);
    !open(lib as usize).is_null()
}

fn open(lib: usize) -> *mut c_void {
    static OPEN: [OnceLock<usize>; 4] = [const { OnceLock::new() }; 4];
    let at = OPEN[lib].get_or_init(|| {
        // SAFETY: the name ends in a zero. These are the system's own libraries, and they stay loaded.
        let at = unsafe { libc::dlopen(FILES[lib].as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if at.is_null() {
            // SAFETY: after a failure it is null or a text, which is valid until the next call on this thread.
            let why = unsafe { libc::dlerror() };
            let why = if why.is_null() { c"unknown" } else { unsafe { CStr::from_ptr(why) } };
            log::warn!("Warble goes on without a library: {}", why.to_string_lossy());
        }
        at as usize
    });
    *at as *mut c_void
}

#[cfg(target_arch = "x86_64")]
mod calls {
    use super::*;

    /// What the code below knows of each function.
    #[repr(C)]
    struct Call {
        /// Where a call goes. At first that is `first`, which asks `find`.
        to: std::sync::atomic::AtomicUsize,
        name: *const std::ffi::c_char,
        lib: usize,
    }

    unsafe extern "C" {
        pub static warble_late: u8;
    }

    extern "C" fn find(call: &Call) -> usize {
        let lib = open(call.lib);
        let real = match lib.is_null() {
            true => std::ptr::null_mut(),
            // SAFETY: the library is open and the name ends in a zero.
            false => unsafe { libc::dlsym(lib, call.name) },
        };
        let to = match real.is_null() {
            // SAFETY: the name is one of the constants below.
            true => missing(call.lib, unsafe { CStr::from_ptr(call.name) }),
            false => real as usize,
        };
        call.to.store(to, std::sync::atomic::Ordering::Release);
        to
    }

    /// What a function says that isn't there. Most give nothing back, or a number that is taken for a failure. None of them
    /// writes to what it was given, which every caller has emptied before.
    fn missing(lib: usize, name: &CStr) -> usize {
        extern "C" fn nothing() -> usize {
            0
        }
        extern "C" fn yes() -> usize {
            1
        }
        extern "C" fn no_such_file() -> isize {
            -(libc::ENOENT as isize)
        }
        match name.to_bytes() {
            // cpal and dbus take these for granted and would end the thread. Everything after them may fail.
            b"snd_config_update" | b"snd_config_update_free_global" => nothing as *const () as usize,
            b"dbus_threads_init_default" => yes as *const () as usize,
            _ if lib == Lib::Alsa as usize => no_such_file as *const () as usize,
            _ => nothing as *const () as usize,
        }
    }

    // What a call came with may still be in these registers, and has to be there again when it goes on.
    std::arch::global_asm!(
        ".pushsection .text.warble_late,\"ax\",@progbits",
        ".hidden warble_late",
        ".globl warble_late",
        "warble_late:",
        "sub rsp, 192",
        "mov [rsp], rdi",
        "mov [rsp + 8], rsi",
        "mov [rsp + 16], rdx",
        "mov [rsp + 24], rcx",
        "mov [rsp + 32], r8",
        "mov [rsp + 40], r9",
        "mov [rsp + 48], rax",
        "movaps [rsp + 64], xmm0",
        "movaps [rsp + 80], xmm1",
        "movaps [rsp + 96], xmm2",
        "movaps [rsp + 112], xmm3",
        "movaps [rsp + 128], xmm4",
        "movaps [rsp + 144], xmm5",
        "movaps [rsp + 160], xmm6",
        "movaps [rsp + 176], xmm7",
        "mov rdi, [rsp + 192]",
        "call {find}",
        "mov r11, rax",
        "mov rdi, [rsp]",
        "mov rsi, [rsp + 8]",
        "mov rdx, [rsp + 16]",
        "mov rcx, [rsp + 24]",
        "mov r8, [rsp + 32]",
        "mov r9, [rsp + 40]",
        "mov rax, [rsp + 48]",
        "movaps xmm0, [rsp + 64]",
        "movaps xmm1, [rsp + 80]",
        "movaps xmm2, [rsp + 96]",
        "movaps xmm3, [rsp + 112]",
        "movaps xmm4, [rsp + 128]",
        "movaps xmm5, [rsp + 144]",
        "movaps xmm6, [rsp + 160]",
        "movaps xmm7, [rsp + 176]",
        "add rsp, 200",
        "jmp r11",
        ".popsection",
        find = sym find,
    );

    macro_rules! late {
        ($lib:ident: $($name:ident)*) => {
            $(std::arch::global_asm!(
                ".pushsection .text.warble_late,\"ax\",@progbits",
                concat!(".hidden ", stringify!($name)),
                concat!(".globl ", stringify!($name)),
                concat!(".type ", stringify!($name), ",@function"),
                concat!(stringify!($name), ":"),
                "jmp [rip + 3f]",
                "2:",
                "lea r11, [rip + 3f]",
                "push r11",
                "jmp warble_late",
                ".popsection",
                ".pushsection .data.warble_late,\"aw\",@progbits",
                ".p2align 3",
                "3:",
                ".quad 2b",
                ".quad 4f",
                ".quad {lib}",
                ".popsection",
                ".pushsection .rodata.warble_late,\"a\",@progbits",
                "4:",
                concat!(".asciz \"", stringify!($name), "\""),
                ".popsection",
                lib = const Lib::$lib as usize,
            );)*
        };
    }

    #[rustfmt::skip]
    late! { Alsa:
        snd_card_next snd_config_update snd_config_update_free_global snd_ctl_card_info snd_ctl_card_info_free
        snd_ctl_card_info_get_name snd_ctl_card_info_malloc snd_ctl_close snd_ctl_open snd_ctl_pcm_info
        snd_ctl_pcm_next_device snd_device_name_free_hint snd_device_name_get_hint snd_device_name_hint
        snd_pcm_avail_delay snd_pcm_bytes_to_frames snd_pcm_close snd_pcm_format_physical_width snd_pcm_get_params
        snd_pcm_hw_params snd_pcm_hw_params_any snd_pcm_hw_params_can_resume snd_pcm_hw_params_copy
        snd_pcm_hw_params_current snd_pcm_hw_params_free snd_pcm_hw_params_get_buffer_size_max
        snd_pcm_hw_params_get_channels_max snd_pcm_hw_params_get_channels_min snd_pcm_hw_params_get_period_size
        snd_pcm_hw_params_get_period_size_max snd_pcm_hw_params_get_period_size_min snd_pcm_hw_params_get_rate_max
        snd_pcm_hw_params_get_rate_min snd_pcm_hw_params_malloc snd_pcm_hw_params_set_access
        snd_pcm_hw_params_set_buffer_size_near snd_pcm_hw_params_set_channels snd_pcm_hw_params_set_format
        snd_pcm_hw_params_set_period_size_near snd_pcm_hw_params_set_rate snd_pcm_hw_params_supports_audio_ts_type
        snd_pcm_hw_params_test_channels snd_pcm_hw_params_test_format snd_pcm_hw_params_test_rate snd_pcm_info
        snd_pcm_info_free snd_pcm_info_get_name snd_pcm_info_get_stream snd_pcm_info_malloc snd_pcm_info_set_device
        snd_pcm_info_set_stream snd_pcm_info_set_subdevice snd_pcm_open snd_pcm_pause snd_pcm_poll_descriptors
        snd_pcm_poll_descriptors_count snd_pcm_poll_descriptors_revents snd_pcm_prepare snd_pcm_readi snd_pcm_resume
        snd_pcm_start snd_pcm_state snd_pcm_status snd_pcm_status_get_audio_htstamp snd_pcm_status_get_htstamp
        snd_pcm_status_get_state snd_pcm_status_get_trigger_htstamp snd_pcm_status_set_audio_htstamp_config
        snd_pcm_status_sizeof snd_pcm_sw_params snd_pcm_sw_params_current snd_pcm_sw_params_free snd_pcm_sw_params_malloc
        snd_pcm_sw_params_set_avail_min snd_pcm_sw_params_set_start_threshold snd_pcm_sw_params_set_tstamp_mode
        snd_pcm_sw_params_set_tstamp_type snd_pcm_type snd_pcm_writei
    }

    #[rustfmt::skip]
    late! { PipeWire:
        pw_context_connect pw_context_connect_fd pw_context_destroy pw_context_new pw_core_disconnect pw_deinit pw_init
        pw_main_loop_destroy pw_main_loop_get_loop pw_main_loop_new pw_main_loop_quit pw_main_loop_run pw_properties_free
        pw_properties_new pw_properties_set pw_proxy_destroy pw_proxy_get_type pw_stream_add_listener pw_stream_connect
        pw_stream_dequeue_buffer pw_stream_destroy pw_stream_disconnect pw_stream_get_node_id pw_stream_get_time_n
        pw_stream_new pw_stream_queue_buffer pw_stream_set_active pw_stream_update_params
    }

    #[rustfmt::skip]
    late! { DBus:
        dbus_bus_get_private dbus_connection_add_filter dbus_connection_close dbus_connection_send_with_reply_and_block
        dbus_connection_set_exit_on_disconnect dbus_connection_set_watch_functions dbus_connection_unref dbus_error_free
        dbus_error_init dbus_free dbus_message_get_type dbus_message_iter_append_basic dbus_message_iter_close_container
        dbus_message_iter_get_arg_type dbus_message_iter_get_basic dbus_message_iter_get_signature dbus_message_iter_init
        dbus_message_iter_init_append dbus_message_iter_next dbus_message_iter_open_container dbus_message_iter_recurse
        dbus_message_new_method_call dbus_message_ref dbus_message_unref dbus_set_error dbus_set_error_from_message
        dbus_signature_validate_single dbus_threads_init_default dbus_validate_bus_name dbus_validate_interface
        dbus_validate_member dbus_validate_path dbus_watch_get_enabled dbus_watch_get_flags dbus_watch_get_unix_fd
    }

    #[rustfmt::skip]
    late! { Udev:
        udev_device_get_action udev_device_get_devnode udev_device_get_property_value udev_device_get_syspath
        udev_device_new_from_syspath udev_device_unref udev_enumerate_add_match_property
        udev_enumerate_add_match_subsystem udev_enumerate_get_list_entry udev_enumerate_new udev_enumerate_scan_devices
        udev_enumerate_unref udev_list_entry_get_name udev_list_entry_get_next udev_monitor_enable_receiving
        udev_monitor_filter_add_match_subsystem_devtype udev_monitor_get_fd udev_monitor_new_from_netlink
        udev_monitor_receive_device udev_monitor_unref udev_new udev_unref
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn dbus_validate_path(path: *const std::ffi::c_char, error: *mut c_void) -> u32;
    }

    #[test]
    fn a_call_arrives_as_it_was_made() {
        // SAFETY: the text ends in a zero, and the error may be null.
        let valid = |p: &CStr| unsafe { dbus_validate_path(p.as_ptr(), std::ptr::null_mut()) };
        if has(Lib::DBus) {
            // The second time it goes straight there.
            assert_eq!([valid(c"/a/b"), valid(c"/a/b"), valid(c"a//b")], [1, 1, 0]);
        }
    }
}
