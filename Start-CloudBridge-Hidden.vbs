Set fso = CreateObject("Scripting.FileSystemObject")
Set shell = CreateObject("WScript.Shell")
dir = fso.GetParentFolderName(WScript.ScriptFullName)
exe = dir & "\target\release\cloudbridge.exe"
If fso.FileExists(exe) Then
    shell.CurrentDirectory = dir
    shell.Run """" & exe & """ ui", 0, False
Else
    MsgBox "CloudBridge executable not found. Run: cargo build --release", 48, "CloudBridge"
End If
