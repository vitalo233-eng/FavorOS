@{
    GUID = 'b3a5d6f1-6a55-4c0e-8a0e-1f8f2ad5b7c4'
    Author = 'FavorOS'
    Copyright = 'FavorOS, GPL-3.0-or-later'
    Description = 'Commands of Windows modules that PowerShell itself does not bring, as far as FavorOS has what they show'
    ModuleVersion = '1.0.0'
    CompatiblePSEditions = @('Core')
    PowerShellVersion = '7.0'
    RootModule = 'FavorOS.Compat.psm1'
    FunctionsToExport = 'Get-NetAdapter', 'Get-NetIPAddress', 'Get-NetIPConfiguration', 'Test-NetConnection', 'Resolve-DnsName',
        'Get-Volume', 'Get-AppxPackage', 'Get-AppxProvisionedPackage', 'Add-AppxPackage', 'Remove-AppxPackage',
        'Get-MpComputerStatus', 'Get-MpPreference', 'Add-MpPreference', 'Set-MpPreference', 'Remove-MpPreference',
        'Get-NetFirewallRule', 'New-NetFirewallRule', 'Set-NetFirewallRule', 'Remove-NetFirewallRule', 'Enable-NetFirewallRule',
        'Disable-NetFirewallRule', 'Get-WindowsOptionalFeature', 'Enable-WindowsOptionalFeature'
    CmdletsToExport = @()
    VariablesToExport = @()
    AliasesToExport = 'gip', 'tnc'
}
