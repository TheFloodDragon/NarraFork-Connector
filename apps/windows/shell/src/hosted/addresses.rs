//! Enumerate live LAN adapters only for an explicitly enabled wildcard listener. Never change the firewall.
use std::{
    collections::BTreeSet,
    mem::size_of,
    net::{Ipv4Addr, Ipv6Addr},
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR},
    NetworkManagement::{
        IpHelper::{
            GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
            GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6},
};

pub(super) fn lan_urls(listener: crate::managed_process::Listener) -> Vec<String> {
    let port = listener.bind.port();
    if !listener.bind.ip().is_unspecified() {
        return Vec::new();
    }
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut bytes = 16 * 1024u32;
    let mut storage = Vec::<usize>::new();
    for _ in 0..3 {
        if !(128..=1024 * 1024).contains(&bytes) {
            return Vec::new();
        }
        storage.resize((bytes as usize).div_ceil(size_of::<usize>()), 0);
        let code = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                null(),
                storage.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if code == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if code != NO_ERROR {
            return Vec::new();
        }
        let mut urls = BTreeSet::new();
        let mut adapter = storage.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        let mut adapter_count = 0;
        while !adapter.is_null() && adapter_count < 256 {
            adapter_count += 1;
            let row = unsafe { &*adapter };
            if row.OperStatus == IfOperStatusUp {
                let mut unicast = row.FirstUnicastAddress;
                let mut address_count = 0;
                while !unicast.is_null() && address_count < 256 && urls.len() < 64 {
                    address_count += 1;
                    let address = unsafe { &*unicast };
                    let socket = address.Address.lpSockaddr;
                    if !socket.is_null() {
                        let family = unsafe { (*socket).sa_family };
                        if (listener.bind.is_ipv4() || listener.dual_stack)
                            && family == AF_INET
                            && address.Address.iSockaddrLength as usize >= size_of::<SOCKADDR_IN>()
                        {
                            let socket = unsafe { &*socket.cast::<SOCKADDR_IN>() };
                            let ip = Ipv4Addr::from(
                                unsafe { socket.sin_addr.S_un.S_addr }.to_ne_bytes(),
                            );
                            if !ip.is_loopback()
                                && !ip.is_unspecified()
                                && !ip.is_multicast()
                                && !ip.is_broadcast()
                            {
                                urls.insert(format!("http://{ip}:{port}/"));
                            }
                        } else if (listener.bind.is_ipv6() || listener.dual_stack)
                            && family == AF_INET6
                            && address.Address.iSockaddrLength as usize >= size_of::<SOCKADDR_IN6>()
                        {
                            let socket = unsafe { &*socket.cast::<SOCKADDR_IN6>() };
                            let ip = Ipv6Addr::from(unsafe { socket.sin6_addr.u.Byte });
                            // Link-local addresses require a zone identifier and cannot be a stable Web origin.
                            if !ip.is_loopback()
                                && !ip.is_unspecified()
                                && !ip.is_multicast()
                                && !ip.is_unicast_link_local()
                            {
                                urls.insert(format!("http://[{ip}]:{port}/"));
                            }
                        }
                    }
                    unicast = address.Next;
                }
            }
            adapter = row.Next;
        }
        return urls.into_iter().collect();
    }
    Vec::new()
}
