# Gives an exe the Clutch icon (the mark drawn by tray.rs), using the resource API built into Windows.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Res {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] public static extern IntPtr BeginUpdateResource(string f, bool delete);
    [DllImport("kernel32.dll", SetLastError = true)] public static extern bool UpdateResource(IntPtr h, IntPtr type, IntPtr name, ushort lang, byte[] data, int size);
    [DllImport("kernel32.dll", SetLastError = true)] public static extern bool EndUpdateResource(IntPtr h, bool discard);
}
'@
function New-Mark([int]$n) {
    $b = New-Object Drawing.Bitmap $n, $n
    $g = [Drawing.Graphics]::FromImage($b); $g.SmoothingMode = 'AntiAlias'
    $light = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(236, 232, 225))
    $mark = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(255, 125, 77))
    $g.FillRectangle((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(23, 25, 30))), 0, 0, $n, $n)
    foreach ($r in @(.09, .12, .11, .76), @(.80, .12, .11, .76), @(.09, .12, .24, .11), @(.67, .12, .24, .11), @(.09, .77, .24, .11), @(.67, .77, .24, .11)) {
        $g.FillRectangle($light, [single]($r[0] * $n), [single]($r[1] * $n), [single]($r[2] * $n), [single]($r[3] * $n))
    }
    $p = foreach ($q in @(.38, .29), @(.70, .5), @(.38, .71)) { New-Object Drawing.PointF ([single]($q[0] * $n)), ([single]($q[1] * $n)) }
    $g.FillPolygon($mark, [Drawing.PointF[]]$p); $g.Dispose()
    $m = New-Object IO.MemoryStream; $b.Save($m, [Drawing.Imaging.ImageFormat]::Png); $b.Dispose()
    , $m.ToArray()
}
$h = [Res]::BeginUpdateResource((Resolve-Path $Exe).Path, $false)
if ($h -eq [IntPtr]::Zero) { throw "Could not open $Exe to set its icon" }
$sizes = 16, 24, 32, 48, 256
$dir = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter $dir
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$ok = $true; $id = 1
foreach ($n in $sizes) {
    $png = New-Mark $n
    $ok = $ok -and [Res]::UpdateResource($h, [IntPtr]3, [IntPtr]$id, 0, $png, $png.Length)  # RT_ICON
    $w.Write([byte]($n % 256)); $w.Write([byte]($n % 256)); $w.Write([uint16]0)
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]$png.Length); $w.Write([uint16]$id); $id++
}
$w.Flush(); $d = $dir.ToArray()
$ok = $ok -and [Res]::UpdateResource($h, [IntPtr]14, [IntPtr]1, 0, $d, $d.Length)  # RT_GROUP_ICON
if (-not [Res]::EndUpdateResource($h, -not $ok) -or -not $ok) { throw "Could not set the icon of $Exe" }
