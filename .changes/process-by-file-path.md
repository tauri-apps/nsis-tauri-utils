---
"nsis_process": patch
"nsis_tauri_utils": patch
---

Add `FindProcessByFilePath` and `ShutdownApp` to find and gracefully shut down running applications by absolute executable path. 

Compared to `FindProcess` and `KillProcess`, they use absolute executable path instead of the executable name and `ShutdownApp` uses Windows Restart Manager instead of calling `TerminateProcess` directly.
