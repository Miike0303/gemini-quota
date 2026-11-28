# Smoke test for flyout visibility: launches the app, drives it through simulated tray clicks,
# and checks the window stays inside the primary work area at the current display scale.
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/tray-smoke.ps1 [-Exe <path>]
param([string]$Exe = "$PSScriptRoot/../target/release/gemini-quota.exe")

Add-Type -TypeDefinition @"
using System; using System.Text; using System.Runtime.InteropServices;
public class SmokeWin {
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, Ri, B; }
  public delegate bool EnumProc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr p);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int cx, int cy, uint f);
  [DllImport("user32.dll")] public static extern bool SystemParametersInfo(uint a, uint p, out R r, uint f);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  public static IntPtr Find(uint pid, string cls, string title) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, p) => {
      uint wp; GetWindowThreadProcessId(h, out wp); if (wp != pid) return true;
      var c = new StringBuilder(256); GetClassName(h, c, 256);
      var t = new StringBuilder(256); GetWindowText(h, t, 256);
      if ((string.IsNullOrEmpty(cls) || c.ToString() == cls) && (string.IsNullOrEmpty(title) || t.ToString() == title)) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
}
"@

[SmokeWin]::SetProcessDPIAware() | Out-Null
$work = New-Object SmokeWin+R
[SmokeWin]::SystemParametersInfo(0x30, 0, [ref]$work, 0) | Out-Null  # SPI_GETWORKAREA, physical px

$WM_USER_TRAYICON = 6002  # tray-icon 0.19 callback message
$WM_LBUTTONUP = 0x0202
$failures = 0

function Check([string]$label, [bool]$expectVisible, [bool]$expectInside) {
  $r = New-Object SmokeWin+R
  [SmokeWin]::GetWindowRect($script:win, [ref]$r) | Out-Null
  $visible = [SmokeWin]::IsWindowVisible($script:win)
  $inside = $r.L -ge $work.L -and $r.T -ge $work.T -and $r.Ri -le $work.Ri -and $r.B -le $work.B
  $ok = ($visible -eq $expectVisible) -and (-not $expectInside -or $inside)
  if (-not $ok) { $script:failures++ }
  "{0} {1,-28} visible={2,-5} rect=({3},{4})-({5},{6})" -f ($(if ($ok) { "PASS" } else { "FAIL" })), $label, $visible, $r.L, $r.T, $r.Ri, $r.B
}

function TrayClick {
  [SmokeWin]::PostMessage($script:tray, $WM_USER_TRAYICON, [IntPtr]::Zero, [IntPtr]$WM_LBUTTONUP) | Out-Null
  Start-Sleep -Milliseconds 800
}

$proc = Start-Process -FilePath $Exe -PassThru
try {
  Start-Sleep -Seconds 3
  $script:win = [SmokeWin]::Find([uint32]$proc.Id, "", "Gemini Quota Monitor")
  $script:tray = [SmokeWin]::Find([uint32]$proc.Id, "tray_icon_app", "")
  if ($script:win -eq [IntPtr]::Zero -or $script:tray -eq [IntPtr]::Zero) { throw "App window or tray window not found" }
  "work area: ($($work.L),$($work.T))-($($work.Ri),$($work.B))"

  Check "launch docks on screen" $true $true
  TrayClick; Check "tray click hides" $false $false
  TrayClick; Check "tray click shows" $true $true
  [SmokeWin]::SetWindowPos($script:win, [IntPtr]::Zero, $work.Ri + 3000, $work.B + 2000, 0, 0, 0x0001 -bor 0x0004) | Out-Null
  TrayClick; TrayClick; Check "off-screen window re-docks" $true $true
}
finally {
  Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
}

if ($failures -gt 0) { "$failures check(s) failed"; exit 1 }
"all checks passed"
