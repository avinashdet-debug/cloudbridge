Set fso = CreateObject("Scripting.FileSystemObject")
Set shell = CreateObject("WScript.Shell")
dir = fso.GetParentFolderName(WScript.ScriptFullName)
exe = dir & "\cloudbridge.exe"
If Not fso.FileExists(exe) Then
    exe = dir & "\target\release\cloudbridge.exe"
End If
If fso.FileExists(exe) Then
    shell.CurrentDirectory = dir
    shell.Run """" & exe & """ ui", 0, False
Else
    MsgBox "CloudBridge executable not found.", 48, "CloudBridge"
End If
