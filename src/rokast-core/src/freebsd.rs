//! What FreeBSD answers by a call of its own, where Linux has `ip` or /proc.
use std::ffi::CStr;
use std::io::Error;
use std::net::Ipv4Addr;

const LINK_STATE_DOWN: u8 = 1; // net/if.h

/// An IPv4 address of an interface that is up.
#[derive(Debug, Clone, PartialEq)]
pub struct Interface {
    pub name: String,
    pub addr: Ipv4Addr,
    pub prefix: u32,
    /// A network of its own with a cable or a Wi-Fi connection: not a tunnel, not the loopback.
    pub home: bool,
}

/// getifaddrs(3): every IPv4 address of the interfaces that are up.
pub fn interfaces() -> std::io::Result<Vec<Interface>> {
    let (mut found, mut unplugged) = (Vec::new(), Vec::new());
    // SAFETY: the list is read only between getifaddrs and freeifaddrs; an address is read as the type its family
    // says, and ifa_data of an AF_LINK entry is an if_data (getifaddrs(3)).
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return Err(Error::last_os_error());
        }
        let mut at = list;
        while let Some(i) = at.as_ref() {
            at = i.ifa_next;
            let has = |f: libc::c_int| i.ifa_flags & f as libc::c_uint != 0;
            let Some(addr) = i.ifa_addr.as_ref().filter(|_| has(libc::IFF_UP)) else { continue };
            let name = CStr::from_ptr(i.ifa_name).to_string_lossy().into_owned();
            let ip = |a: *const libc::sockaddr| u32::from_be((*(a as *const libc::sockaddr_in)).sin_addr.s_addr);
            match libc::c_int::from(addr.sa_family) {
                libc::AF_LINK => {
                    let data = i.ifa_data as *const libc::if_data;
                    if data.as_ref().is_some_and(|d| d.ifi_link_state == LINK_STATE_DOWN) {
                        unplugged.push(name);
                    }
                }
                libc::AF_INET => found.push(Interface {
                    name,
                    addr: ip(addr).into(),
                    prefix: if i.ifa_netmask.is_null() { 32 } else { ip(i.ifa_netmask).count_ones() },
                    home: has(libc::IFF_BROADCAST),
                }),
                _ => {}
            }
        }
        libc::freeifaddrs(list);
    }
    for i in &mut found {
        i.home &= i.prefix < 32 && !unplugged.contains(&i.name);
    }
    Ok(found)
}

/// The interface towards `to` and our address there: a UDP socket is given both without sending anything.
pub fn route(to: Ipv4Addr) -> Result<(String, String), String> {
    let ask = || {
        let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
        s.connect((to, 9))?;
        s.local_addr()
    };
    let ours = ask().map_err(|e| format!("no route to the TV {to}: {e}"))?.ip();
    let all = interfaces().map_err(|e| format!("the interfaces: {e}"))?;
    let on = all.into_iter().find(|i| i.addr == ours).ok_or_else(|| format!("no interface has {ours}"))?;
    Ok((on.name, ours.to_string()))
}

/// Does the system have a sound card (hw.snd.default_unit is not -1)?
pub fn sound_card() -> bool {
    let (mut unit, mut len): (libc::c_int, _) = (-1, std::mem::size_of::<libc::c_int>());
    // SAFETY: the kernel writes at most `len` bytes, the size of `unit`.
    let r = unsafe {
        let to = std::ptr::addr_of_mut!(unit) as *mut libc::c_void;
        libc::sysctlbyname(c"hw.snd.default_unit".as_ptr(), to, &mut len, std::ptr::null(), 0)
    };
    r == 0 && unit >= 0
}

/// The host name without its domain.
pub fn hostname() -> String {
    let mut b = [0u8; 256];
    // SAFETY: the length is that of the buffer, whose last byte stays 0.
    unsafe { libc::gethostname(b.as_mut_ptr() as *mut libc::c_char, b.len() - 1) };
    let name = CStr::from_bytes_until_nul(&b).unwrap_or_default().to_string_lossy().into_owned();
    name.split('.').next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loopback_is_no_home_network() {
        let all = interfaces().unwrap();
        let lo = all.iter().find(|i| i.addr == Ipv4Addr::LOCALHOST).unwrap();
        assert!((lo.name.as_str(), lo.prefix, lo.home) == ("lo0", 8, false), "{lo:?}");
        assert_eq!(route(Ipv4Addr::LOCALHOST).unwrap(), ("lo0".into(), "127.0.0.1".into()));
    }

    #[test]
    fn the_host_name_has_no_domain() {
        assert!(!hostname().is_empty() && !hostname().contains('.'));
    }
}
