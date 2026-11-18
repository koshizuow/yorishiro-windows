# run.ps1 -Tag name -Secs 120 -AppArgs @(...) : run the app (target/app copied next to this script as app\, with the
# Godot editor exe beside it) in the desktop session from ssh, through a scheduled task, and wait until it exits or
# Secs, then print the automation lines of the app's own log (%APPDATA%\yorishiro\logs\godot.log).
# Call it inside PowerShell (Set-ExecutionPolicy -Scope Process Bypass; & .\run.ps1 -AppArgs @(...)), not with
# `powershell -File run.ps1 -AppArgs @(...)`: -File passes @(...) as one string, the app gets no options it knows and
# just sits there with the profile's last model.
param([string]$Tag = 'run', [int]$Secs = 120, [string[]]$AppArgs = @(), [string[]]$GodotArgs = @('--disable-vsync'))
$d = Split-Path -Parent $MyInvocation.MyCommand.Path
$q = { param($s) if ($s -match '\s') { '"' + $s + '"' } else { $s } }
$all = @('--path', "$d\app") + $GodotArgs + @('--') + $AppArgs
$a = New-ScheduledTaskAction -Execute "$d\Godot_v4.7.2-stable_win64.exe" -Argument (($all | ForEach-Object { & $q $_ }) -join ' ') -WorkingDirectory $d
$p = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
Register-ScheduledTask -TaskName "yori-$Tag" -Action $a -Principal $p -Force | Out-Null
Start-ScheduledTask -TaskName "yori-$Tag"
$t = 0; Start-Sleep 4
while ($t -lt $Secs -and (Get-Process Godot_v4.7.2-stable_win64 -ErrorAction SilentlyContinue)) { Start-Sleep 2; $t += 2 }
Stop-Process -Name Godot_v4.7.2-stable_win64 -ErrorAction SilentlyContinue
Unregister-ScheduledTask -TaskName "yori-$Tag" -Confirm:$false
$log = "$env:APPDATA\yorishiro\logs\godot.log"
Select-String -Path $log -Pattern "\[automation\]|SCRIPT ERROR|Parse Error" | ForEach-Object { $_.Line }
