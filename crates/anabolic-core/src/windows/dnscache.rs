// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Names for addresses from Windows' DNS cache, what `ipconfig /displaydns`
//! lists: a connection opened before Anabolic started was looked up then,
//! and the answer is often still cached. Read from the cache only; nothing
//! goes out on the network.
//!
//! Windows 11 26H2 gives the cache's table only to ipconfig.exe and to the
//! WMI provider of Get-DnsClientCache (dnsapi looks at the module that
//! calls); everyone else is told it is empty. The cache is then read the
//! way Get-DnsClientCache reads it, through WMI.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use windows::Win32::NetworkManagement::Dns::{
    DNS_QUERY_NO_WIRE_QUERY, DNS_RECORDA, DNS_RECORDW, DNS_TYPE, DNS_TYPE_A, DNS_TYPE_AAAA,
    DNS_TYPE_CNAME, DnsFree, DnsFreeFlat, DnsFreeRecordList, DnsQuery_W,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

/// One name in the cache (the shape `ipconfig` relies on).
#[repr(C)]
struct CacheEntry {
    next: *mut CacheEntry,
    name: PWSTR,
    kind: u16,
    data_length: u16,
    flags: u32,
}

windows::core::link!("dnsapi.dll" "system" fn DnsGetCacheDataTable(entries: *mut *mut CacheEntry) -> BOOL);
windows::core::link!("dnsapi.dll" "system" fn DnsFlushResolverCache() -> BOOL);

/// Empties the cache, as `ipconfig /flushdns` does.
pub fn flush() -> Result<(), String> {
    if unsafe { DnsFlushResolverCache() }.as_bool() {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread().message())
    }
}

/// Every name in the cache with its addresses, as `ipconfig /displaydns`
/// lists them; read from the cache only.
pub fn entries() -> Vec<crate::dnscache::Cached> {
    let names = cached_names();
    if names.is_empty() {
        return from_wmi().unwrap_or_default();
    }
    names
        .into_iter()
        .map(|name| {
            let (mut addresses, alias4) = cached(&name, DNS_TYPE_A);
            let (six, alias6) = cached(&name, DNS_TYPE_AAAA);
            addresses.extend(six);
            crate::dnscache::Cached {
                name,
                addresses,
                alias: alias4 || alias6,
            }
        })
        .collect()
}

/// The cache as WMI's MSFT_DNSClientCache has it: a record for each answer,
/// under the name that was looked up.
fn from_wmi() -> Option<Vec<crate::dnscache::Cached>> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
    use windows::Win32::System::Wmi::{
        IWbemContext, IWbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
        WBEM_INFINITE, WbemLocator,
    };
    use windows::core::{BSTR, w};

    /// COM for this thread, as long as it is needed.
    struct Com(bool);
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());

    let locator: IWbemLocator =
        unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let none = BSTR::new();
    let services = unsafe {
        locator.ConnectServer(
            &BSTR::from(r"ROOT\StandardCimv2"),
            &none,
            &none,
            &none,
            0,
            &none,
            None::<&IWbemContext>,
        )
    }
    .ok()?;
    // RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE.
    unsafe {
        CoSetProxyBlanket(
            &services,
            10,
            0,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
    }
    .ok()?;
    let rows = unsafe {
        services.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from("SELECT Entry, Type, Section, Data FROM MSFT_DNSClientCache"),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None::<&IWbemContext>,
        )
    }
    .ok()?;

    let mut out: Vec<crate::dnscache::Cached> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    loop {
        let mut row = [None];
        let mut got = 0u32;
        if unsafe { rows.Next(WBEM_INFINITE, &mut row, &mut got) }.is_err() || got == 0 {
            break;
        }
        let Some(record) = row[0].take() else {
            break;
        };
        let get = |name: PCWSTR| {
            let mut v = VARIANT::default();
            unsafe { record.Get(name, 0, &mut v, None, None) }
                .ok()
                .map(|()| v)
        };
        let text = |name: PCWSTR| {
            let v = get(name)?;
            (v.vt() == VT_BSTR)
                .then(|| unsafe { v.Anonymous.Anonymous.Anonymous.bstrVal.to_string() })
        };
        let number = |name: PCWSTR| get(name).and_then(|v| i32::try_from(&v).ok());
        let Some(entry) = text(w!("Entry")).filter(|e| !e.is_empty()) else {
            continue;
        };
        let at = *index.entry(entry.to_ascii_lowercase()).or_insert_with(|| {
            out.push(crate::dnscache::Cached {
                name: entry,
                addresses: Vec::new(),
                alias: false,
            });
            out.len() - 1
        });
        // Only the answers: not the authority's records or additional ones.
        if number(w!("Section")).is_some_and(|s| s != 1) {
            continue;
        }
        match number(w!("Type")) {
            // A, AAAA.
            Some(1 | 28) => {
                // An AAAA record with no address reads "::".
                if let Some(ip) = text(w!("Data")).and_then(|d| d.parse::<IpAddr>().ok())
                    && !(ip.is_ipv6() && ip.is_unspecified())
                    && !out[at].addresses.contains(&ip)
                {
                    out[at].addresses.push(ip);
                }
            }
            // CNAME.
            Some(5) => out[at].alias = true,
            _ => {}
        }
    }
    Some(out)
}

/// The names in the cache.
fn cached_names() -> Vec<String> {
    let mut first: *mut CacheEntry = std::ptr::null_mut();
    if !unsafe { DnsGetCacheDataTable(&mut first) }.as_bool() {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut at = first;
    while !at.is_null() {
        unsafe {
            let entry = &*at;
            if let Ok(name) = entry.name.to_string()
                && !names.contains(&name)
            {
                names.push(name);
            }
            let next = entry.next;
            DnsFree(Some(entry.name.0.cast()), DnsFreeFlat);
            DnsFree(Some(at.cast()), DnsFreeFlat);
            at = next;
        }
    }
    names
}

/// The cached answer for `name`: its addresses, and whether it is an alias
/// (a CNAME) of another name.
fn cached(name: &str, kind: DNS_TYPE) -> (Vec<IpAddr>, bool) {
    let wide = crate::util::wide(name);
    let mut first: *mut DNS_RECORDA = std::ptr::null_mut();
    let err = unsafe {
        DnsQuery_W(
            PCWSTR(wide.as_ptr()),
            kind,
            DNS_QUERY_NO_WIRE_QUERY,
            None,
            &mut first,
            None,
        )
    };
    if err.0 != 0 || first.is_null() {
        return (Vec::new(), false);
    }
    let mut addresses = Vec::new();
    let mut alias = false;
    let mut at = first.cast::<DNS_RECORDW>();
    while !at.is_null() {
        let r = unsafe { &*at };
        match DNS_TYPE(r.wType) {
            DNS_TYPE_A => addresses.push(IpAddr::V4(Ipv4Addr::from(
                unsafe { r.Data.A.IpAddress }.to_ne_bytes(),
            ))),
            DNS_TYPE_AAAA => addresses.push(IpAddr::V6(Ipv6Addr::from(unsafe {
                r.Data.AAAA.Ip6Address.IP6Byte
            }))),
            DNS_TYPE_CNAME => alias = true,
            _ => {}
        }
        at = r.pNext;
    }
    unsafe { DnsFree(Some(first.cast_const().cast()), DnsFreeRecordList) };
    (addresses, alias)
}

/// Address -> the name it was looked up by, from the cache. Aliases win:
/// "www.microsoft.com" says more than the CDN name it points to.
pub fn names() -> HashMap<IpAddr, Arc<str>> {
    let cache = entries();
    let mut map: HashMap<IpAddr, Arc<str>> = HashMap::new();
    let aliases = cache.iter().filter(|c| c.alias);
    for c in aliases.chain(cache.iter().filter(|c| !c.alias)) {
        for ip in &c.addresses {
            map.entry(*ip).or_insert_with(|| Arc::from(c.name.as_str()));
        }
    }
    map
}

#[cfg(test)]
mod tests {
    /// Answers in the cache live as long as their TTL, seconds for a CDN,
    /// so what is in it at test time is anyone's guess; this walks and
    /// frees whatever is there.
    #[test]
    fn reads_the_cache() {
        use std::net::ToSocketAddrs;
        let _ = "www.microsoft.com:443".to_socket_addrs();
        let cache = super::entries();
        assert!(!cache.is_empty());
        assert!(cache.iter().any(|c| !c.addresses.is_empty()));
        assert!(!super::names().is_empty());
    }
}
