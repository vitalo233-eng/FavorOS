# Commands of Windows' own modules (NetTCPIP, Defender, Appx, …) that scripts and installers use.
# What FavorOS has is shown; what it does not have says so and changes nothing.

function Get-Interface { [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() }

function Get-Index($Interface) { try { $Interface.GetIPProperties().GetIPv4Properties().Index } catch { 0 } }

function Get-NetAdapter {
    [CmdletBinding()] param([Parameter(Position = 0)][SupportsWildcards()][string[]]$Name = '*', [switch]$Physical, [switch]$IncludeHidden)
    foreach ($i in Get-Interface) {
        if ($i.NetworkInterfaceType -eq 'Loopback' -or -not ($Name | Where-Object { $i.Name -like $_ })) { continue }
        [pscustomobject]@{
            Name = $i.Name; InterfaceDescription = $i.Description; ifIndex = (Get-Index $i)
            Status = $(if ($i.OperationalStatus -eq 'Up') { 'Up' } else { 'Disconnected' })
            MacAddress = ($i.GetPhysicalAddress().ToString() -replace '(..)(?!$)', '$1-')
            LinkSpeed = $(if ($i.Speed -ge 1e9) { '{0} Gbps' -f ($i.Speed / 1e9) } elseif ($i.Speed -gt 0) { '{0} Mbps' -f ($i.Speed / 1e6) } else { '0 bps' })
        }
    }
}

function Get-NetIPAddress {
    [CmdletBinding()] param([Parameter(Position = 0)][string[]]$IPAddress, [string]$AddressFamily, [string]$InterfaceAlias, [int]$InterfaceIndex)
    foreach ($i in Get-Interface) {
        if ($InterfaceAlias -and $i.Name -notlike $InterfaceAlias) { continue }
        foreach ($a in $i.GetIPProperties().UnicastAddresses) {
            $family = if ($a.Address.AddressFamily -eq 'InterNetwork') { 'IPv4' } else { 'IPv6' }
            $index = Get-Index $i
            if (($AddressFamily -and $AddressFamily -ne $family) -or ($InterfaceIndex -and $InterfaceIndex -ne $index) -or
                ($IPAddress -and "$($a.Address)" -notin $IPAddress)) { continue }
            [pscustomobject]@{ IPAddress = "$($a.Address)"; InterfaceIndex = $index; InterfaceAlias = $i.Name
                AddressFamily = $family; PrefixLength = $a.PrefixLength; AddressState = 'Preferred' }
        }
    }
}

function Get-NetIPConfiguration {
    [CmdletBinding()] param([Parameter(Position = 0)][string]$InterfaceAlias = '*', [switch]$All)
    foreach ($i in Get-Interface) {
        if ($i.NetworkInterfaceType -eq 'Loopback' -or $i.Name -notlike $InterfaceAlias) { continue }
        $p = $i.GetIPProperties()
        [pscustomobject]@{ InterfaceAlias = $i.Name; InterfaceDescription = $i.Description
            IPv4Address = @($p.UnicastAddresses.Address | Where-Object AddressFamily -EQ 'InterNetwork' | ForEach-Object ToString)
            IPv4DefaultGateway = @($p.GatewayAddresses.Address | Where-Object { $_ } | ForEach-Object ToString | Select-Object -Unique)
            DNSServer = @($p.DnsAddresses | ForEach-Object ToString) }
    }
}

function Test-NetConnection {
    [CmdletBinding()] param([Parameter(Position = 0)][Alias('RemoteAddress', 'cn')][string]$ComputerName = 'example.com',
        [Alias('RemotePort')][int]$Port, [ValidateSet('HTTP', 'RDP', 'SMB', 'WINRM')][string]$CommonTCPPort, [string]$InformationLevel)
    if ($CommonTCPPort) { $Port = @{ HTTP = 80; RDP = 3389; SMB = 445; WINRM = 5985 }[$CommonTCPPort] }
    $out = [ordered]@{ ComputerName = $ComputerName; RemoteAddress = $null }
    try { $out.RemoteAddress = "$([System.Net.Dns]::GetHostAddresses($ComputerName)[0])" } catch { }
    if ($Port) {
        $tcp = [System.Net.Sockets.TcpClient]::new()
        $ok = try { $tcp.ConnectAsync($ComputerName, $Port).Wait(5000) -and $tcp.Connected } catch { $false } finally { $tcp.Dispose() }
        $out.RemotePort = $Port; $out.TcpTestSucceeded = $ok
    } else {
        $r = try { [System.Net.NetworkInformation.Ping]::new().Send($ComputerName, 4000) } catch { $null }
        $out.PingSucceeded = [bool]($r -and $r.Status -eq 'Success')
        $out.PingReplyDetails = $(if ($r) { "$($r.RoundtripTime) ms" })
    }
    if ($InformationLevel -eq 'Quiet') { if ($Port) { $out.TcpTestSucceeded } else { $out.PingSucceeded } } else { [pscustomobject]$out }
}

function Resolve-DnsName {
    [CmdletBinding()] param([Parameter(Mandatory, Position = 0, ValueFromPipeline)][string]$Name, [Parameter(Position = 1)][string]$Type, [string[]]$Server)
    process {
        if ($Type -and $Type -notin 'A', 'AAAA', 'A_AAAA') { Write-Error "Resolve-DnsName: records of the type $Type are not supported here; use nslookup."; return }
        try {
            foreach ($a in [System.Net.Dns]::GetHostAddresses($Name)) {
                $t = if ($a.AddressFamily -eq 'InterNetwork') { 'A' } else { 'AAAA' }
                if ($Type -in 'A', 'AAAA' -and $Type -ne $t) { continue }
                [pscustomobject]@{ Name = $Name; Type = $t; IPAddress = "$a" }
            }
        } catch { Write-Error "$Name : $($_.Exception.GetBaseException().Message)" }
    }
}

function Get-Volume {
    [CmdletBinding()] param([Parameter(Position = 0)][char[]]$DriveLetter)
    foreach ($d in [System.IO.DriveInfo]::GetDrives()) {
        if (-not $d.IsReady -or ($DriveLetter -and $d.Name[0] -notin $DriveLetter)) { continue }
        [pscustomobject]@{ DriveLetter = $d.Name[0]; FriendlyName = $d.VolumeLabel; FileSystemType = $d.DriveFormat
            DriveType = "$($d.DriveType)"; HealthStatus = 'Healthy'; SizeRemaining = $d.AvailableFreeSpace; Size = $d.TotalSize }
    }
}

# Packages of the Microsoft Store are not registered in a Windows way: none to list.
function Get-AppxPackage { [CmdletBinding()] param([Parameter(Position = 0)][string]$Name, [Parameter(ValueFromRemainingArguments)]$Rest, [switch]$AllUsers) }
function Get-AppxProvisionedPackage { [CmdletBinding()] param([switch]$Online, [Parameter(ValueFromRemainingArguments)]$Rest) }
function Add-AppxPackage { [CmdletBinding()] param([Parameter(Position = 0)][string]$Path, [Parameter(ValueFromRemainingArguments)]$Rest)
    Write-Error 'FavorOS does not install packages with Add-AppxPackage: open the file from Files or install the program from the Store.' }
function Remove-AppxPackage { [CmdletBinding()] param([Parameter(Position = 0, ValueFromPipeline)]$Package, [Parameter(ValueFromRemainingArguments)]$Rest) process { } }

# There is no Windows Defender: its state says so, exclusions have nothing to act on.
function Get-MpComputerStatus { [CmdletBinding()] param()
    [pscustomobject]@{ AMServiceEnabled = $false; AntispywareEnabled = $false; AntivirusEnabled = $false
        RealTimeProtectionEnabled = $false; IsTamperProtected = $false } }
function Get-MpPreference { [CmdletBinding()] param()
    [pscustomobject]@{ DisableRealtimeMonitoring = $true; ExclusionPath = @(); ExclusionProcess = @(); ExclusionExtension = @() } }
foreach ($n in 'Add-MpPreference', 'Set-MpPreference', 'Remove-MpPreference') {
    Set-Item "function:$n" { [CmdletBinding()] param([Parameter(ValueFromRemainingArguments)]$Rest) Write-Verbose 'Windows Defender is not present' }
}

# The firewall of FavorOS asks about programs itself and is not changed from here.
function Get-NetFirewallRule { [CmdletBinding()] param([Parameter(ValueFromRemainingArguments)]$Rest) }
foreach ($n in 'New', 'Set', 'Remove', 'Enable', 'Disable') {
    Set-Item "function:$n-NetFirewallRule" { [CmdletBinding()] param([Parameter(ValueFromRemainingArguments)]$Rest)
        Write-Warning 'FavorOS: the firewall is set in Settings; nothing was changed.' }
}

function Get-WindowsOptionalFeature { [CmdletBinding()] param([switch]$Online, [string]$FeatureName, [Parameter(ValueFromRemainingArguments)]$Rest) }
function Enable-WindowsOptionalFeature { [CmdletBinding()] param([switch]$Online, [string]$FeatureName, [Parameter(ValueFromRemainingArguments)]$Rest)
    Write-Error "FavorOS has no Windows feature $FeatureName." }

Set-Alias gip Get-NetIPConfiguration; Set-Alias tnc Test-NetConnection
Export-ModuleMember -Function *-* -Alias gip, tnc
