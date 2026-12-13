#![allow(dead_code, missing_docs, unused_imports, clippy::all)]
pub mod server {
    use wayland_protocols::ext::data_control::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_protocols::ext::data_control::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("./protocols/astrea-clipboard-persistence-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("./protocols/astrea-clipboard-persistence-v1.xml");
}
