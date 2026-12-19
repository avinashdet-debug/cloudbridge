Set fso = CreateObject("Scripting.FileSystemObject")
Set shell = CreateObject("WScript.Shell")
dir = fso.GetParentFolderName(WScript.ScriptFullName)
exe = dir & "\cloudbridge.exe"
If Not fso.FileExists(exe) Then
    exe = dir & "\target\release\cloudbridge.exe"
End If
If fso.FileExists(exe) Then
    shell.CurrentDirectory = dir
    shell.Run """" & exe & """ ui --no-open", 0, False
End If
