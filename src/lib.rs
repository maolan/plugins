#![deny(dead_code)]
#![recursion_limit = "256"]

use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null,
};

use maolan_clap::ffi::{
    CLAP_PLUGIN_FACTORY_ID, CLAP_VERSION, clap_host, clap_plugin, clap_plugin_descriptor,
    clap_plugin_entry, clap_plugin_factory,
};

pub mod bitcrusher;
pub mod chorus;
pub mod common;
pub mod compressor;
pub mod correct;
pub mod deesser;
pub mod delay;
pub mod drums;
pub mod eq;
pub mod flanger;
pub mod formant;
pub mod gate;
pub mod invert;
pub mod kick;
pub mod lag;
pub mod limiter;
pub mod modeler;
pub mod phaser;
pub mod random;
pub mod reverb;
pub mod sampler;
pub mod saturator;
pub mod simd;
pub mod stereo;
pub mod synth;
pub mod transient;
pub mod tuner;
pub mod vocoder;
pub mod volume;
pub mod wah;

type DescriptorFn = unsafe fn() -> *const clap_plugin_descriptor;
type CreateFn = unsafe fn(*const clap_host, *const c_char) -> *const clap_plugin;

struct PluginApi {
    descriptor: DescriptorFn,
    create: CreateFn,
}

static PLUGINS: [PluginApi; 28] = [
    PluginApi {
        descriptor: eq::clap_descriptor_ptr,
        create: eq::clap_create_plugin,
    },
    PluginApi {
        descriptor: compressor::clap_descriptor_ptr,
        create: compressor::clap_create_plugin,
    },
    PluginApi {
        descriptor: gate::clap_descriptor_ptr,
        create: gate::clap_create_plugin,
    },
    PluginApi {
        descriptor: invert::clap_descriptor_ptr,
        create: invert::clap_create_plugin,
    },
    PluginApi {
        descriptor: lag::clap_descriptor_ptr,
        create: lag::clap_create_plugin,
    },
    PluginApi {
        descriptor: limiter::clap_descriptor_ptr,
        create: limiter::clap_create_plugin,
    },
    PluginApi {
        descriptor: saturator::clap_descriptor_ptr,
        create: saturator::clap_create_plugin,
    },
    PluginApi {
        descriptor: drums::clap_descriptor_ptr,
        create: drums::clap_create_plugin,
    },
    PluginApi {
        descriptor: modeler::clap_descriptor_ptr,
        create: modeler::clap_create_plugin,
    },
    PluginApi {
        descriptor: reverb::clap_descriptor_ptr,
        create: reverb::clap_create_plugin,
    },
    PluginApi {
        descriptor: delay::clap_descriptor_ptr,
        create: delay::clap_create_plugin,
    },
    PluginApi {
        descriptor: deesser::clap_descriptor_ptr,
        create: deesser::clap_create_plugin,
    },
    PluginApi {
        descriptor: stereo::clap_descriptor_ptr,
        create: stereo::clap_create_plugin,
    },
    PluginApi {
        descriptor: kick::clap_descriptor_ptr,
        create: kick::clap_create_plugin,
    },
    PluginApi {
        descriptor: volume::clap_descriptor_ptr,
        create: volume::clap_create_plugin,
    },
    PluginApi {
        descriptor: synth::clap_descriptor_ptr,
        create: synth::clap_create_plugin,
    },
    PluginApi {
        descriptor: correct::clap_descriptor_ptr,
        create: correct::clap_create_plugin,
    },
    PluginApi {
        descriptor: tuner::clap_descriptor_ptr,
        create: tuner::clap_create_plugin,
    },
    PluginApi {
        descriptor: wah::clap_descriptor_ptr,
        create: wah::clap_create_plugin,
    },
    PluginApi {
        descriptor: sampler::clap_descriptor_ptr,
        create: sampler::clap_create_plugin,
    },
    PluginApi {
        descriptor: chorus::clap_descriptor_ptr,
        create: chorus::clap_create_plugin,
    },
    PluginApi {
        descriptor: phaser::clap_descriptor_ptr,
        create: phaser::clap_create_plugin,
    },
    PluginApi {
        descriptor: formant::clap_descriptor_ptr,
        create: formant::clap_create_plugin,
    },
    PluginApi {
        descriptor: flanger::clap_descriptor_ptr,
        create: flanger::clap_create_plugin,
    },
    PluginApi {
        descriptor: vocoder::clap_descriptor_ptr,
        create: vocoder::clap_create_plugin,
    },
    PluginApi {
        descriptor: transient::clap_descriptor_ptr,
        create: transient::clap_create_plugin,
    },
    PluginApi {
        descriptor: bitcrusher::clap_descriptor_ptr,
        create: bitcrusher::clap_create_plugin,
    },
    PluginApi {
        descriptor: random::clap_descriptor_ptr,
        create: random::clap_create_plugin,
    },
];

unsafe extern "C-unwind" fn factory_get_plugin_count(_factory: *const clap_plugin_factory) -> u32 {
    PLUGINS.len() as u32
}

unsafe extern "C-unwind" fn factory_get_plugin_descriptor(
    _factory: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    PLUGINS
        .get(index as usize)
        .map(|p| unsafe { (p.descriptor)() })
        .unwrap_or(null())
}

unsafe extern "C-unwind" fn factory_create_plugin(
    _factory: *const clap_plugin_factory,
    host: *const clap_host,
    plugin_id: *const c_char,
) -> *const clap_plugin {
    if host.is_null() || plugin_id.is_null() {
        return null();
    }

    let requested = unsafe { CStr::from_ptr(plugin_id) };
    for plugin in &PLUGINS {
        let desc = unsafe { (plugin.descriptor)() };
        if desc.is_null() {
            continue;
        }
        let id_ptr = unsafe { (*desc).id };
        if id_ptr.is_null() {
            continue;
        }
        let this_id = unsafe { CStr::from_ptr(id_ptr) };
        if this_id == requested {
            return unsafe { (plugin.create)(host, plugin_id) };
        }
    }
    null()
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_get_plugin_count),
    get_plugin_descriptor: Some(factory_get_plugin_descriptor),
    create_plugin: Some(factory_create_plugin),
};

unsafe extern "C-unwind" fn entry_init(_plugin_path: *const c_char) -> bool {
    let name = std::env::var("MAOLAN_BILLBOARD_NAME")
        .unwrap_or_else(|_| common::bus::default_billboard_name());
    if let Err(error) = common::bus::init_billboard(&name) {
        tracing::warn!(%error, "Failed to initialize the plugin instance registry");
    }
    true
}

unsafe extern "C-unwind" fn entry_deinit() {}

unsafe extern "C-unwind" fn entry_get_factory(factory_id: *const c_char) -> *const c_void {
    if factory_id.is_null() {
        return null();
    }
    let factory_id = unsafe { CStr::from_ptr(factory_id) };
    if factory_id == CLAP_PLUGIN_FACTORY_ID {
        &raw const FACTORY as *const _ as *const c_void
    } else {
        null()
    }
}

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
#[used]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_get_factory),
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn factory_exports_unique_descriptors_including_new_effects() {
        assert_eq!(unsafe { factory_get_plugin_count(null()) }, 28);
        let mut ids = HashSet::new();
        for index in 0..PLUGINS.len() as u32 {
            let descriptor = unsafe { factory_get_plugin_descriptor(null(), index) };
            assert!(!descriptor.is_null());
            let id = unsafe { CStr::from_ptr((*descriptor).id) }
                .to_str()
                .expect("plugin ID should be UTF-8")
                .to_string();
            assert!(ids.insert(id), "duplicate plugin ID at index {index}");
        }
        assert!(ids.contains("rs.maolan.correct"));
        assert!(ids.contains("rs.maolan.transient"));
        assert!(ids.contains("rs.maolan.bitcrusher"));
        assert!(ids.contains("rs.maolan.invert"));
        assert!(ids.contains("rs.maolan.lag"));
        assert!(ids.contains("rs.maolan.transient"));
    }
}
