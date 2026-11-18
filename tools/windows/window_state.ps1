# winstate.ps1 : every top-level window of the Godot app processes: visible, minimized, rectangle, title (desktop session)
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices;
public class WS {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  public struct RECT { public int L, T, R, B; }
}
"@
try {
$pids = @((Get-Process Godot* -ErrorAction SilentlyContinue).Id)
$out = @()
[WS]::EnumWindows({ param($h, $l)
  $p = 0; [void][WS]::GetWindowThreadProcessId($h, [ref]$p)
  if ($pids -contains $p) {
    $r = New-Object WS+RECT; [void][WS]::GetWindowRect($h, [ref]$r)
    $sb = New-Object Text.StringBuilder 256; [void][WS]::GetWindowText($h, $sb, 256)
    $script:out += "pid $p visible $([WS]::IsWindowVisible($h)) minimized $([WS]::IsIconic($h)) rect $($r.L),$($r.T),$($r.R),$($r.B) title '$($sb)'"
  }
  return $true }, [IntPtr]::Zero) | Out-Null
Add-Type -AssemblyName System.Windows.Forms
$out += "screens: " + (([System.Windows.Forms.Screen]::AllScreens | ForEach-Object { "$($_.DeviceName) $($_.Bounds)" }) -join "; ")
$out | Set-Content $PSScriptRoot\winstate.txt
} catch { "$_" | Set-Content $PSScriptRoot\winstate.txt }
