//! Windows 11 only shows a verb in its new menu when it is an `IExplorerCommand` declared by a package, so this DLL
//! is registered through a sparse package (packaging/windows/shellmenu.ps1).
#![cfg(windows)]

use std::{cell::Cell, ffi::c_void, os::windows::process::CommandExt, path::PathBuf, process::Command};
use windows::{
    core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, HSTRING, PWSTR},
    Win32::{
        Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, S_FALSE, S_OK},
        System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl},
        UI::Shell::{
            IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
            SHStrDupW, ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, SIGDN_FILESYSPATH,
        },
    },
};

/// The CLSID the package manifest points at.
const CLSID_QUICDROP: GUID = GUID::from_u128(0x69E739CC_D4C2_4D41_AA75_CE795D340714);

const CREATE_NEW_CONSOLE: u32 = 0x10;

fn bin_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("quicdrop").join("bin")
}

fn title(text: &str) -> Result<PWSTR> {
    unsafe { SHStrDupW(&HSTRING::from(text)) }
}

fn devices() -> Vec<String> {
    let folder =
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Microsoft").join("Windows").join("SendTo");
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let name = file.strip_prefix("QuicDrop - ")?.strip_suffix(".lnk")?.to_string();
            (!name.contains(' ')).then_some(name)
        })
        .collect();
    names.sort();
    names
}

#[implement(IExplorerCommand)]
struct Root;

impl IExplorerCommand_Impl for Root_Impl {
    fn GetTitle(&self, _: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        title("QuicDrop")
    }
    fn GetIcon(&self, _: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        title(&bin_dir().join("quicdrop.ico").to_string_lossy())
    }
    fn GetToolTip(&self, _: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID_QUICDROP)
    }
    fn GetState(&self, _: Ref<'_, IShellItemArray>, _: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }
    fn Invoke(&self, _: Ref<'_, IShellItemArray>, _: Ref<'_, IBindCtx>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        let mut list: Vec<IExplorerCommand> = devices()
            .into_iter()
            .map(|d| {
                Item { label: format!("Send to {d}"), args: vec!["send".into(), "--pause".into(), d], one: false }
                    .into()
            })
            .collect();
        list.push(Item { label: "Get a link".into(), args: vec!["share".into(), "--pause".into()], one: true }.into());
        Ok(Items { list, pos: Cell::new(0) }.into())
    }
}

#[implement(IExplorerCommand)]
struct Item {
    label: String,
    args: Vec<String>,
    one: bool,
}

impl IExplorerCommand_Impl for Item_Impl {
    fn GetTitle(&self, _: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        title(&self.label)
    }
    fn GetIcon(&self, _: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetToolTip(&self, _: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(GUID::zeroed())
    }
    fn GetState(&self, _: Ref<'_, IShellItemArray>, _: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }
    fn Invoke(&self, items: Ref<'_, IShellItemArray>, _: Ref<'_, IBindCtx>) -> Result<()> {
        let mut paths: Vec<String> = Vec::new();
        if let Some(items) = items.as_ref() {
            unsafe {
                for i in 0..items.GetCount()? {
                    let name = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                    let path = name.to_string();
                    CoTaskMemFree(Some(name.0 as *const c_void));
                    paths.push(path?);
                    if self.one {
                        break;
                    }
                }
            }
        }
        if paths.is_empty() {
            return Ok(());
        }
        Command::new(bin_dir().join("qd.exe"))
            .args(&self.args)
            .args(&paths)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map_err(|_| windows::core::Error::from(E_NOTIMPL))?;
        Ok(())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumExplorerCommand)]
struct Items {
    list: Vec<IExplorerCommand>,
    pos: Cell<usize>,
}

impl IEnumExplorerCommand_Impl for Items_Impl {
    fn Next(&self, celt: u32, out: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        let mut got = 0u32;
        while got < celt && self.pos.get() < self.list.len() {
            unsafe { out.add(got as usize).write(Some(self.list[self.pos.get()].clone())) };
            self.pos.set(self.pos.get() + 1);
            got += 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = got };
        }
        if got == celt {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn Skip(&self, n: u32) -> Result<()> {
        self.pos.set((self.pos.get() + n as usize).min(self.list.len()));
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        self.pos.set(0);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(Items { list: self.list.clone(), pos: Cell::new(self.pos.get()) }.into())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<'_, IUnknown>, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let root: IUnknown = Root.into();
        unsafe { root.query(iid, object).ok() }
    }
    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM with valid pointers: `clsid` and `iid` point at GUIDs, `object` at a place for the interface.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if clsid.is_null() || *clsid != CLSID_QUICDROP {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = Factory.into();
        factory.query(iid, object)
    }
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    // The surrogate (dllhost) unloads us with the process; never be unloaded earlier.
    S_FALSE
}
