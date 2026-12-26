# Install or upgrade the rdp-use Windows guest companion from the read-only
# RDP release drive (\\tsclient\RdpUseRelease) into protected Program Files.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)]
  [ValidatePattern('^[0-9a-fA-F]{64}$')]
  [string]$Sha256,

  [Parameter(Mandatory = $false)]
  [string]$Executable = '\\tsclient\RdpUseRelease\rdp-use-companion.exe'
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$stage = $null

try {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = New-Object Security.Principal.WindowsPrincipal($identity)
  if (-not $identity.IsSystem -and -not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'RDP_USE_COMPANION_ELEVATION_REQUIRED: run from an elevated administrator PowerShell or SYSTEM.'
  }

  $Sha256 = $Sha256.ToLowerInvariant()
  $programFiles = [Environment]::GetEnvironmentVariable('ProgramW6432')
  if (-not $programFiles) { $programFiles = $env:ProgramFiles }
  if (-not $programFiles) { throw 'RDP_USE_COMPANION_ROOT_UNAVAILABLE: Program Files is unavailable.' }

  $vendorRoot = Join-Path $programFiles 'RdpUse'
  $root = Join-Path $vendorRoot 'Companion'
  foreach ($candidate in @($vendorRoot, $root)) {
    if ((Test-Path -LiteralPath $candidate) -and ((Get-Item -LiteralPath $candidate -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
      throw 'RDP_USE_COMPANION_ROOT_INVALID: installation paths must not be reparse points.'
    }
  }

  $null = New-Item -ItemType Directory -Force -Path $root
  $dirAcl = New-Object Security.AccessControl.DirectorySecurity
  $dirAcl.SetSecurityDescriptorSddlForm('O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;RX;;;BU)')
  Set-Acl -LiteralPath $root -AclObject $dirAcl

  # Harden descendants (SYSTEM/Administrators full control; Users read/execute only).
  foreach ($item in @(Get-ChildItem -LiteralPath $root -Recurse -Force)) {
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
      throw 'RDP_USE_COMPANION_ROOT_INVALID: installation contains a reparse point.'
    }
    if ($item.PSIsContainer) {
      Set-Acl -LiteralPath $item.FullName -AclObject $dirAcl
    } else {
      $fileAcl = New-Object Security.AccessControl.FileSecurity
      $fileAcl.SetSecurityDescriptorSddlForm('O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;RX;;;BU)')
      Set-Acl -LiteralPath $item.FullName -AclObject $fileAcl
    }
  }

  # Wait briefly for the read-only RDP release drive to materialize on fresh logon.
  $deadline = (Get-Date).AddSeconds(15)
  while (-not (Test-Path -LiteralPath $Executable) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 300
  }
  if (-not (Test-Path -LiteralPath $Executable)) {
    throw "RDP_USE_COMPANION_DRIVE_UNAVAILABLE: release artifact not found at $Executable (check RDP drive redirection policy)."
  }

  $source = Get-Item -LiteralPath $Executable
  if ($source.PSIsContainer -or ($source.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'RDP_USE_COMPANION_EXECUTABLE_INVALID: expected a regular file.'
  }

  $stage = Join-Path $root ([Guid]::NewGuid().ToString('N') + '.staged')
  Copy-Item -LiteralPath $source.FullName -Destination $stage -Force
  $size = (Get-Item -LiteralPath $stage).Length
  if ($size -lt 1 -or $size -gt 134217728 -or $size -ne $source.Length) {
    throw 'RDP_USE_COMPANION_SIZE_INVALID: executable is empty, oversized, or incomplete.'
  }
  $actualHash = (Get-FileHash -LiteralPath $stage -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actualHash -ne $Sha256) {
    throw "RDP_USE_COMPANION_HASH_MISMATCH: expected $Sha256, got $actualHash."
  }

  $versionDir = Join-Path $root ('versions\' + $Sha256)
  $null = New-Item -ItemType Directory -Force -Path $versionDir
  $targetExe = Join-Path $versionDir 'rdp-use-companion.exe'
  if (Test-Path -LiteralPath $targetExe) {
    $existingHash = (Get-FileHash -LiteralPath $targetExe -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($existingHash -ne $Sha256) {
      throw 'RDP_USE_COMPANION_VERSION_CONFLICT: existing immutable version digest differs.'
    }
    Remove-Item -LiteralPath $stage -Force
  } else {
    Move-Item -LiteralPath $stage -Destination $targetExe -Force
  }
  $stage = $null

  # Stop any running old instance before registering/restarting the scheduled task.
  Get-Process -Name 'rdp-use-companion' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

  $outFile = Join-Path $root 'autostart.out'
  $errFile = Join-Path $root 'autostart.err'
  $proc = Start-Process -FilePath $targetExe -ArgumentList 'autostart', 'install' -Wait -PassThru -NoNewWindow -RedirectStandardOutput $outFile -RedirectStandardError $errFile
  $stdout = ((Get-Content -LiteralPath $outFile -Raw -ErrorAction SilentlyContinue) + '').Trim()
  $stderr = ((Get-Content -LiteralPath $errFile -Raw -ErrorAction SilentlyContinue) + '').Trim()
  Remove-Item -LiteralPath $outFile, $errFile -Force -ErrorAction SilentlyContinue
  if ($proc.ExitCode -ne 0) {
    throw "RDP_USE_COMPANION_AUTOSTART_FAILED: $stderr $stdout"
  }
  $autostart = if ($stdout) { $stdout | ConvertFrom-Json } else { @{ installed = $true } }
  @{
    installed = $true
    path = $targetExe
    sha256 = $Sha256
    bytes = $size
    autostart = $autostart
  } | ConvertTo-Json -Compress -Depth 6
} catch {
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
} finally {
  if ($stage -and (Test-Path -LiteralPath $stage)) {
    Remove-Item -LiteralPath $stage -Force -ErrorAction SilentlyContinue
  }
}
