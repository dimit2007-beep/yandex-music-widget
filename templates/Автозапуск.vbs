' Автозапуск виджета и часов вместе с Windows: переключатель.
' Первый запуск - включить, повторный - выключить.
' Пути берутся из этой папки: после переноса папки запусти файл ещё раз,
' чтобы обновить автозапуск.
Option Explicit
Dim fso, sh, dir_, widget, clock, key, nameW, nameC
Dim curW, curC, eW, eC, same, msg

Set fso = CreateObject("Scripting.FileSystemObject")
Set sh = CreateObject("WScript.Shell")
dir_ = fso.GetParentFolderName(WScript.ScriptFullName)
widget = dir_ & "\YMMusicWidget.exe"
clock = dir_ & "\YMClock.exe"

If Not fso.FileExists(widget) Or Not fso.FileExists(clock) Then
  sh.Popup "Рядом с этим файлом нет YMMusicWidget.exe или YMClock.exe." & vbCrLf & _
           "Положи скрипт в папку с программой.", 15, "Автозапуск", 48
  WScript.Quit
End If

key = "HKCU\Software\Microsoft\Windows\CurrentVersion\Run\"
nameW = "YMMusicWidget"
nameC = "YMMusicWidgetClock"

On Error Resume Next
curW = sh.RegRead(key & nameW)
eW = Err.Number
Err.Clear
curC = sh.RegRead(key & nameC)
eC = Err.Number
Err.Clear
On Error GoTo 0

same = (eW = 0) And (eC = 0) And _
       (LCase(curW) = LCase("""" & widget & """")) And _
       (LCase(curC) = LCase("""" & clock & """"))

If same Then
  On Error Resume Next
  sh.RegDelete key & nameW
  sh.RegDelete key & nameC
  On Error GoTo 0
  msg = "Автозапуск выключен: виджет и часы больше не будут стартовать с Windows."
Else
  sh.RegWrite key & nameW, """" & widget & """", "REG_SZ"
  sh.RegWrite key & nameC, """" & clock & """", "REG_SZ"
  msg = "Автозапуск включён: виджет и часы будут стартовать вместе с Windows."
End If

If InStr(LCase(WScript.FullName), "wscript") > 0 Then
  sh.Popup msg, 5, "Автозапуск", 64
End If
