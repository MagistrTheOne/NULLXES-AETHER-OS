# Explicitly opt-in, local-only clipboard bridge for AETHER COM2.
# Run in Windows PowerShell -STA while QEMU's localhost serial server is active.
param([ValidateRange(1,65535)][int]$Port = 18482)
$ErrorActionPreference = 'Stop'
$client = New-Object System.Net.Sockets.TcpClient
try {
    $client.Connect('127.0.0.1', $Port)
    $client.NoDelay = $true
    $stream = $client.GetStream()
    Write-Host 'AETHER clipboard connected. Ctrl+C / Ctrl+Shift+C / Ctrl+V in guest terminal.' -ForegroundColor Cyan
    Write-Host 'Only explicit guest requests read or replace the Windows clipboard. Close this window to disconnect.'
    $line = New-Object System.Text.StringBuilder
    $discard = $false
    while (($byte = $stream.ReadByte()) -ge 0) {
        if ($byte -ne 10) {
            if (!$discard) {
                if ($line.Length -ge 8194 -or $byte -lt 32 -or $byte -gt 126) { $discard = $true }
                else { [void]$line.Append([char]$byte) }
            }
            continue
        }
        $msg = $line.ToString()
        [void]$line.Clear()
        if ($discard) { $discard = $false; continue }
        if ($msg -cmatch '^C ([0-9a-f]{2,8192})$') {
            $hex = $Matches[1]
            if ($hex.Length % 2 -ne 0) { continue }
            $data = New-Object byte[] ($hex.Length / 2)
            for ($i = 0; $i -lt $data.Length; $i++) {
                $data[$i] = [Convert]::ToByte($hex.Substring($i * 2, 2), 16)
            }
            if (@($data | Where-Object { ($_ -ne 10) -and ($_ -lt 32 -or $_ -gt 126) }).Count -ne 0) { continue }
            try { Set-Clipboard -Value ([Text.Encoding]::ASCII.GetString($data).Replace("`n", "`r`n")) -ErrorAction Stop }
            catch { Write-Warning 'Windows clipboard copy unavailable.' }
        }
        elseif ($msg -cmatch '^P ([0-9a-f]{16})$') {
            $id = $Matches[1]
            try {
                $value = Get-Clipboard -Raw -Format Text -ErrorAction Stop
                if ($null -eq $value) { $value = '' }
                $value = ([string]$value -split '[\r\n]', 2)[0]
                $value = $value -replace '[^\x20-\x7e]', ''
                if ($value.Length -gt 192) { Write-Warning 'Clipboard line exceeds 192 characters; paste rejected.'; $value = '' }
                $hex = [BitConverter]::ToString([Text.Encoding]::ASCII.GetBytes($value)).Replace('-', '').ToLowerInvariant()
                $reply = [Text.Encoding]::ASCII.GetBytes("V $id $hex" + [char]10)
                $stream.Write($reply, 0, $reply.Length)
                $stream.Flush()
            }
            catch { Write-Warning 'Windows clipboard paste unavailable; guest uses its local clipboard.' }
        }
    }
}
finally { $client.Close() }
