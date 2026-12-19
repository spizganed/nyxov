Add-Type @"
using System; using System.Runtime.InteropServices;
public static class Hdr {
  [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint flags, out uint nPath, out uint nMode);
  [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint flags, ref uint nPath, byte[] paths, ref uint nMode, byte[] modes, IntPtr topo);
  [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo(byte[] packet);
  [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo(byte[] packet);
  const int PATH = 72, MODE = 64;
  static byte[] Header(int type, int size, byte[] paths, int i) {
    var b = new byte[size]; BitConverter.GetBytes(type).CopyTo(b, 0); BitConverter.GetBytes(size).CopyTo(b, 4);
    Array.Copy(paths, i * PATH + 20, b, 8, 8);   // targetInfo.adapterId (LUID)
    Array.Copy(paths, i * PATH + 28, b, 16, 4);  // targetInfo.id
    return b; }
  static byte[] Paths(out int n) {
    uint np, nm; GetDisplayConfigBufferSizes(2, out np, out nm);
    var p = new byte[np * PATH]; var m = new byte[nm * MODE];
    int r = QueryDisplayConfig(2, ref np, p, ref nm, m, IntPtr.Zero); n = r == 0 ? (int)np : 0; return p; }
  // per active target: "supported,enabled"
  public static string State() { int n; var p = Paths(out n); var s = "";
    for (int i = 0; i < n; i++) { var b = Header(9, 32, p, i); int r = DisplayConfigGetDeviceInfo(b);
      uint v = BitConverter.ToUInt32(b, 20); s += (r == 0 ? ((v & 1) + "," + ((v >> 1) & 1)) : "err" + r) + " "; }
    return s.Trim(); }
  // type 15 (Win11 24H2+): bits = supported, active, _, limitedByPolicy, hdrSupported, hdrUserEnabled, wcgSupported, wcgUserEnabled; mode 0 SDR, 1 WCG, 2 HDR
  public static string State2() { int n; var p = Paths(out n); var s = "";
    for (int i = 0; i < n; i++) { var b = Header(15, 36, p, i); int r = DisplayConfigGetDeviceInfo(b);
      uint v = BitConverter.ToUInt32(b, 20); int mode = BitConverter.ToInt32(b, 32);
      s += (r == 0 ? ("bits=" + Convert.ToString(v & 0xFF, 2).PadLeft(8, '0') + " mode=" + (mode == 2 ? "HDR" : mode == 1 ? "WCG" : mode == 0 ? "SDR" : mode.ToString())) : "err" + r) + " "; }
    return s.Trim(); }
  public static string Set(bool on) { int n; var p = Paths(out n); var s = "";
    for (int i = 0; i < n; i++) { var g = Header(9, 32, p, i); DisplayConfigGetDeviceInfo(g);
      if ((BitConverter.ToUInt32(g, 20) & 1) == 0) continue;
      var b = Header(10, 24, p, i); BitConverter.GetBytes(on ? 1u : 0u).CopyTo(b, 20); s += DisplayConfigSetDeviceInfo(b) + " "; }
    return s.Trim(); }
}
"@
if ($args[0] -eq "off") { "set: " + [Hdr]::Set($false) | Add-Content "$env:USERPROFILE\revry-bench\hdrlog.txt"; Start-Sleep 3 }
"state: " + [Hdr]::State() + " | info2: " + [Hdr]::State2() | Set-Content "$env:USERPROFILE\revry-bench\hdrstate.txt"
