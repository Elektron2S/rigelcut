$ErrorActionPreference = 'Stop'

$appDir = Join-Path $env:LOCALAPPDATA 'RigelCut'
$extDir = Join-Path $env:APPDATA 'inkscape\extensions\rigelcut'
$exe = Join-Path $appDir 'rigelcut.exe'

New-Item -ItemType Directory -Force -Path $appDir, $extDir | Out-Null
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'rigelcut.exe') -Destination $exe -Force
foreach ($file in 'LICENSE', 'LICENSING.md', 'THIRD_PARTY_NOTICES.md') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $appDir -Force
}
foreach ($file in 'rigelcut_send.inx', 'rigelcut_send.py') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "inkscape\$file") -Destination $extDir -Force
}

$classes = [Microsoft.Win32.Registry]::CurrentUser
$scheme = $classes.CreateSubKey('Software\Classes\rigelcut')
try {
    $scheme.SetValue('', 'URL:RigelCut Protocol')
    $scheme.SetValue('URL Protocol', '')
    $command = $scheme.CreateSubKey('shell\open\command')
    try {
        $command.SetValue('', ('"{0}" "%1"' -f $exe))
    } finally {
        $command.Dispose()
    }
} finally {
    $scheme.Dispose()
}

Write-Host "Installed RigelCut at $exe. Restart Inkscape to load the extension."
