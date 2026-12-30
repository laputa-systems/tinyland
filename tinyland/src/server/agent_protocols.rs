//! The protocols for agents that `wayland-protocols` lacks: virtual pointers and keyboards, and the windows of a copy.
#![allow(dead_code, non_camel_case_types, unused_imports, unused_unsafe, unused_variables, non_upper_case_globals, non_snake_case, missing_docs)]

macro_rules! protocol {
    ($name:ident, $path:literal $(, $import:path)?) => {
        pub mod $name {
            use wayland_server;
            use wayland_server::protocol::*;
            $(use $import::{server::*};)?

            mod __interfaces {
                use wayland_server::protocol::__interfaces::*;
                $(use $import::{server::__interfaces::*};)?
                wayland_scanner::generate_interfaces!($path);
            }
            use self::__interfaces::*;

            wayland_scanner::generate_server_code!($path);
        }
    };
}

protocol!(virtual_pointer, "./protocols/wlr-virtual-pointer-unstable-v1.xml");
protocol!(virtual_keyboard, "./protocols/virtual-keyboard-unstable-v1.xml");
protocol!(observer, "./protocols/tinyland-observer-v1.xml", wayland_protocols::ext::image_copy_capture::v1);
