//! Windows HKCU Run auto-start helper.
//! Automatically cleans up legacy `MiHyperConnectLite` entries so upgrades never launch duplicates.
use anyhow::Result;

pub fn set_enabled(enabled: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let name = "HyperDrop";
        let legacy_name = "MiHyperConnectLite";

        // Remove legacy Run value if present so upgraded users don't run two daemons.
        let mut del_legacy = Command::new("reg");
        del_legacy.args(["delete", key, "/v", legacy_name, "/f"]);
        del_legacy.creation_flags(0x0800_0000);
        let _ = del_legacy.output();

        if enabled {
            let cmd = format!("\"{}\" --daemon", exe.display());
            let mut c = Command::new("reg");
            c.args(["add", key, "/v", name, "/t", "REG_SZ", "/d", &cmd, "/f"]);
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            let _ = c.output()?;
        } else {
            let mut c = Command::new("reg");
            c.args(["delete", key, "/v", name, "/f"]);
            c.creation_flags(0x0800_0000);
            let _ = c.output()?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (enabled, exe);
        Ok(())
    }
}
