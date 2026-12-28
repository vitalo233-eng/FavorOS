@{
    GUID = '5b0f0f2c-7d0e-4c5e-9f55-2f4ab4f7b7d1'
    Author = 'FavorOS'
    Copyright = 'FavorOS, GPL-3.0-or-later'
    Description = 'CIM and WMI commands over System.Management: Wine has WMI (wbemprox) but no mi.dll'
    ModuleVersion = '7.0.0.0'
    CompatiblePSEditions = @('Core')
    PowerShellVersion = '7.0'
    RootModule = 'CimCmdlets.psm1'
    FunctionsToExport = 'Get-CimInstance', 'Get-CimClass', 'Invoke-CimMethod', 'Get-CimSession', 'New-CimSession',
        'New-CimSessionOption', 'Remove-CimSession', 'Get-WmiObject', 'Invoke-WmiMethod'
    CmdletsToExport = @()
    VariablesToExport = @()
    AliasesToExport = 'gcim', 'icim', 'gcms', 'ncms', 'rcms', 'ncso', 'gcls', 'gwmi', 'iwmi'
}
