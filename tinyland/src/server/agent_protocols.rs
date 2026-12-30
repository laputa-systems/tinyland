//! The protocols of virtual pointers and keyboards, which `wayland-protocols` lacks.
#![allow(dead_code, non_camel_case_types, unused_imports, unused_unsafe, unused_variables, non_upper_case_globals, non_snake_case, missing_docs)]

macro_rules! protocol {
    ($name:ident, $path:literal) => {
        pub mod $name {
            use wayland_server;
            use wayland_server::protocol::*;

            mod __interfaces {
                use wayland_server::protocol::__interfaces::*;
                wayland_scanner::generate_interfaces!($path);
            }
            use self::__interfaces::*;

            wayland_scanner::generate_server_code!($path);
        }
    };
}

protocol!(virtual_pointer, "./protocols/wlr-virtual-pointer-unstable-v1.xml");
protocol!(virtual_keyboard, "./protocols/virtual-keyboard-unstable-v1.xml");
