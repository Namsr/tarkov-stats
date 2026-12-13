use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub(super) struct Verifier {
    slots: Arc<Semaphore>,
    cache: Mutex<HashMap<IpAddr, (bool, Instant)>>,
}

impl Verifier {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(4)),
            cache: Mutex::default(),
        }
    }

    pub async fn verified(&self, ip: IpAddr, ua: &str) -> bool {
        let ua = ua.to_ascii_lowercase();
        if !ua.contains("googlebot") && !ua.contains("google-inspectiontool") {
            return false;
        }
        if let Ok(cache) = self.cache.lock()
            && let Some((result, until)) = cache.get(&ip)
            && Instant::now() < *until
        {
            return *result;
        }
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return false;
        };
        let job = tokio::task::spawn_blocking(move || {
            // The permit follows the blocking resolver even after the async timeout.
            let _slot = slot;
            confirm(ip)
        });
        let result = matches!(
            tokio::time::timeout(Duration::from_millis(450), job).await,
            Ok(Ok(true))
        );
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() >= 1000
                && let Some(old) = cache.keys().next().copied()
            {
                cache.remove(&old);
            }
            cache.insert(
                ip,
                (
                    result,
                    Instant::now() + Duration::from_secs(if result { 600 } else { 60 }),
                ),
            );
        }
        result
    }
}

#[cfg(unix)]
fn confirm(ip: IpAddr) -> bool {
    use std::{ffi::CStr, net::ToSocketAddrs};
    let mut name = [0 as libc::c_char; 1025];
    fn lookup<T>(addr: &T, name: &mut [libc::c_char; 1025]) -> bool {
        // SAFETY: addr is initialized to its platform's correct socket address layout.
        // The resolver only borrows it and writes at most name.len() chars here.
        unsafe {
            libc::getnameinfo(
                std::ptr::from_ref(addr).cast(),
                std::mem::size_of::<T>() as libc::socklen_t,
                name.as_mut_ptr(),
                name.len() as libc::socklen_t,
                std::ptr::null_mut(),
                0,
                libc::NI_NAMEREQD,
            ) == 0
        }
    }
    let valid = match ip {
        IpAddr::V4(ip) => {
            // SAFETY: a zero-filled sockaddr_in is valid POD; populate address and family.
            let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            addr.sin_family = libc::AF_INET as libc::sa_family_t;
            addr.sin_addr.s_addr = u32::from_ne_bytes(ip.octets());
            lookup(&addr, &mut name)
        }
        IpAddr::V6(ip) => {
            // SAFETY: a zero-filled sockaddr_in6 is valid POD; populate address and family.
            let mut addr: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            addr.sin6_addr.s6_addr = ip.octets();
            lookup(&addr, &mut name)
        }
    };
    if !valid {
        return false;
    }
    // SAFETY: name has a fixed initialized buffer and a successful getnameinfo
    // provides a NUL-terminated hostname.
    let Ok(name) = unsafe { CStr::from_ptr(name.as_ptr()) }.to_str() else {
        return false;
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if !matches!(name.as_str(), "googlebot.com" | "google.com")
        && !name.ends_with(".googlebot.com")
        && !name.ends_with(".google.com")
    {
        return false;
    }
    // A trailing dot prevents search-domain substitution of the verified name.
    (format!("{name}."), 0)
        .to_socket_addrs()
        .is_ok_and(|mut addresses| addresses.any(|address| address.ip() == ip))
}

#[cfg(not(unix))]
fn confirm(_ip: IpAddr) -> bool {
    false
}
