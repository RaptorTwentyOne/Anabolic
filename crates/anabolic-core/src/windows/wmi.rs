// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! WMI, as much of it as is used: the rows of a WQL query in a namespace,
//! each property as text or as a number.

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemContext, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WbemLocator,
};
use windows::core::{BSTR, PCWSTR};

use crate::util::wide;

/// How long one row may take: a provider that hangs does not hold the
/// thread for good.
const ROW_MS: i32 = 10_000;
/// WBEM_FLAG_CONNECT_USE_MAX_WAIT: connecting gives up after two minutes
/// instead of never.
const CONNECT_USE_MAX_WAIT: i32 = 0x80;

/// One row of a query's answer.
pub(crate) struct Row(IWbemClassObject);

impl Row {
    fn get(&self, name: &str) -> Option<VARIANT> {
        let name = wide(name);
        let mut v = VARIANT::default();
        unsafe { self.0.Get(PCWSTR(name.as_ptr()), 0, &mut v, None, None) }
            .ok()
            .map(|()| v)
    }

    pub(crate) fn text(&self, name: &str) -> Option<String> {
        let v = self.get(name)?;
        (v.vt() == VT_BSTR).then(|| unsafe { v.Anonymous.Anonymous.Anonymous.bstrVal.to_string() })
    }

    /// A number. WMI gives its 64-bit ones as text.
    pub(crate) fn number(&self, name: &str) -> Option<i64> {
        let v = self.get(name)?;
        if v.vt() == VT_BSTR {
            return unsafe { v.Anonymous.Anonymous.Anonymous.bstrVal.to_string() }
                .trim()
                .parse()
                .ok();
        }
        i32::try_from(&v).ok().map(i64::from)
    }
}

/// COM for this thread, as long as it is needed. A thread that has it in
/// another mode already keeps its own.
struct Com(bool);

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// A namespace to ask, on the thread that connected to it.
pub(crate) struct Wmi {
    // Before `_com`: let go of while COM is still there.
    services: IWbemServices,
    _com: Com,
}

impl Wmi {
    /// None when the namespace is not there or may not be read.
    pub(crate) fn connect(namespace: &str) -> Option<Self> {
        let com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let none = BSTR::new();
        let services = unsafe {
            locator.ConnectServer(
                &BSTR::from(namespace),
                &none,
                &none,
                &none,
                CONNECT_USE_MAX_WAIT,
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
        Some(Self {
            services,
            _com: com,
        })
    }

    /// The rows a WQL query gives, handed to `each` one by one. None when
    /// the query fails.
    pub(crate) fn query(&self, wql: &str, mut each: impl FnMut(&Row)) -> Option<()> {
        let rows = unsafe {
            self.services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(wql),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None::<&IWbemContext>,
            )
        }
        .ok()?;
        let mut any = false;
        loop {
            let mut row = [None];
            let mut got = 0u32;
            let result = unsafe { rows.Next(ROW_MS, &mut row, &mut got) };
            if result.is_err() {
                // A query that is refused fails at its first row.
                return any.then_some(());
            }
            if got == 0 {
                break;
            }
            let Some(record) = row[0].take() else {
                break;
            };
            any = true;
            each(&Row(record));
        }
        Some(())
    }
}

/// The rows a WQL query gives in a namespace ("ROOT\StandardCimv2"). None
/// when the namespace is not there, may not be read, or the query fails.
pub(crate) fn query(namespace: &str, wql: &str, each: impl FnMut(&Row)) -> Option<()> {
    Wmi::connect(namespace)?.query(wql, each)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows' own class answers with this PC's system.
    #[test]
    fn asks_wmi() {
        let mut systems = Vec::new();
        let asked = query(
            r"ROOT\CIMV2",
            "SELECT Caption, NumberOfProcesses, TotalVisibleMemorySize FROM Win32_OperatingSystem",
            |row| {
                systems.push((
                    row.text("Caption"),
                    row.number("NumberOfProcesses"),
                    row.number("TotalVisibleMemorySize"),
                    row.text("NoSuchProperty"),
                ))
            },
        );
        assert_eq!(asked, Some(()));
        assert_eq!(systems.len(), 1);
        let (caption, processes, memory, none) = &systems[0];
        assert!(
            caption.as_deref().is_some_and(|c| c.contains("Windows")),
            "{caption:?}"
        );
        assert!(processes.is_some_and(|n| n > 10), "{processes:?}");
        // A 64-bit number, which WMI hands over as text: KB of memory.
        assert!(memory.is_some_and(|kb| kb > 1_000_000), "{memory:?}");
        assert_eq!(*none, None);
    }

    /// A namespace or a class that is not there is None, not a wait; and
    /// one connection answers more than one question.
    #[test]
    fn what_is_not_there_is_none() {
        assert!(Wmi::connect(r"ROOT\NoSuchNamespaceHere").is_none());
        let wmi = Wmi::connect(r"ROOT\CIMV2").expect("Windows' own namespace");
        assert_eq!(wmi.query("SELECT * FROM NoSuchClassHere", |_| {}), None);
        let mut rows = 0;
        assert_eq!(
            wmi.query("SELECT Name FROM Win32_ComputerSystem", |_| rows += 1),
            Some(())
        );
        assert_eq!(rows, 1);
    }
}
