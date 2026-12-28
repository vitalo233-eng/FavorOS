# CIM and WMI commands over System.Management. The original CimCmdlets needs mi.dll, which Wine
# does not have; WMI itself is there (wbemprox).

function Get-Scope([string]$Namespace) {
    $Namespace = $Namespace -replace '/', '\' -replace '^\\\\[^\\]+\\', ''
    if (-not $Namespace) { $Namespace = 'root\cimv2' }
    $scope = [System.Management.ManagementScope]::new("\\.\$Namespace")
    $scope.Connect()
    $scope
}

function Get-QueryText($ClassName, $Filter, $Property) {
    $what = if ($Property -and $Property -notcontains '*') { $Property -join ',' } else { '*' }
    $q = "SELECT $what FROM $ClassName"
    if ($Filter) { $q += " WHERE $Filter" }
    $q
}

# WMI's object as the one of Get-CimInstance: plain values, dates as dates.
function ConvertTo-CimObject($Object, [string]$Namespace) {
    $class = $Object.ClassPath.ClassName
    $out = [ordered]@{}
    foreach ($p in $Object.Properties) {
        $v = $p.Value
        if ($v -is [string] -and $p.Type -eq 'DateTime') {
            try {
                $v = if ($v -match ':') { [System.Management.ManagementDateTimeConverter]::ToTimeSpan($v) }
                     else { [System.Management.ManagementDateTimeConverter]::ToDateTime($v) }
            } catch { }
        }
        $out[$p.Name] = $v
    }
    $result = [pscustomobject]$out
    $result.PSObject.TypeNames.Insert(0, "Microsoft.Management.Infrastructure.CimInstance#root/cimv2/$class")
    $hidden = @{ CimClass = [pscustomobject]@{ CimClassName = $class }; CimSystemProperties = [pscustomobject]@{
        ClassName = $class; Namespace = $Namespace; ServerName = $env:COMPUTERNAME } }
    foreach ($k in $hidden.Keys) { $result.PSObject.Properties.Add([psnoteproperty]::new($k, $hidden[$k])) }
    $result.PSObject.Properties.Add([psnoteproperty]::new('__Path', [string]$Object.Path.Path))
    $result
}

function Invoke-Query([string]$Namespace, [string]$Query) {
    $searcher = [System.Management.ManagementObjectSearcher]::new((Get-Scope $Namespace),
        [System.Management.ObjectQuery]::new($Query))
    foreach ($o in $searcher.Get()) { $o }
}

function Get-CimInstance {
    [CmdletBinding(DefaultParameterSetName = 'Class')]
    param(
        [Parameter(Mandatory, Position = 0, ParameterSetName = 'Class', ValueFromPipelineByPropertyName)][string]$ClassName,
        [Parameter(Mandatory, ParameterSetName = 'Query')][string]$Query,
        [Parameter(ParameterSetName = 'Query')][string]$QueryDialect,
        [Parameter(Mandatory, ParameterSetName = 'Object', ValueFromPipeline, Position = 0)][object]$InputObject,
        [Parameter(ParameterSetName = 'Class')][string]$Filter,
        [Alias('SelectProperties')][string[]]$Property,
        [string]$Namespace = 'root/cimv2',
        [switch]$KeyOnly, [switch]$Shallow, [uint32]$OperationTimeoutSec,
        [Alias('CN', 'ServerName')][string[]]$ComputerName, [object[]]$CimSession
    )
    process {
        $q = switch ($PSCmdlet.ParameterSetName) {
            'Query' { $Query }
            'Object' { Get-QueryText $InputObject.CimClass.CimClassName }
            default { Get-QueryText $ClassName $Filter $Property }
        }
        try {
            foreach ($o in (Invoke-Query $Namespace $q)) {
                if ($InputObject -and "$($o.Path.Path)" -ne $InputObject.__Path) { continue }
                ConvertTo-CimObject $o $Namespace
            }
        } catch {
            Write-Error -Message "$($_.Exception.GetBaseException().Message)" -Category MetadataError -TargetObject $q
        }
    }
}

function Get-CimClass {
    [CmdletBinding()]
    param([Parameter(Position = 0)][string]$ClassName = '*', [Parameter(Position = 1)][string]$Namespace = 'root/cimv2',
        [string]$MethodName, [string]$PropertyName, [string]$QualifierName, [uint32]$OperationTimeoutSec,
        [string[]]$ComputerName, [object[]]$CimSession)
    if ($ClassName -match '[*?]') {
        Write-Error 'Get-CimClass needs the full name of a class here.'
        return
    }
    try {
        $c = [System.Management.ManagementClass]::new((Get-Scope $Namespace), [System.Management.ManagementPath]::new($ClassName), $null)
        $c.Get()
        [pscustomobject]@{ CimClassName = $ClassName; CimClassMethods = @($c.Methods); CimClassProperties = @($c.Properties) }
    } catch { Write-Error -Message "$($_.Exception.GetBaseException().Message)" -TargetObject $ClassName }
}

function Invoke-Method($Target, [string]$Name, $Arguments) {
    $in = $null
    if ($Arguments -is [System.Collections.IDictionary] -and $Arguments.Count) {
        $in = $Target.GetMethodParameters($Name)
        foreach ($k in $Arguments.Keys) { $in[$k] = $Arguments[$k] }
    }
    $r = $Target.InvokeMethod($Name, $in, $null)
    $out = [ordered]@{}
    if ($r) { foreach ($p in $r.Properties) { $out[$p.Name] = $p.Value } }
    [pscustomobject]$out
}

function Invoke-CimMethod {
    [CmdletBinding(SupportsShouldProcess, DefaultParameterSetName = 'Class')]
    param(
        [Parameter(Mandatory, Position = 0, ParameterSetName = 'Class')][string]$ClassName,
        [Parameter(Mandatory, ParameterSetName = 'Object', ValueFromPipeline, Position = 0)][object]$InputObject,
        [Parameter(Mandatory, ParameterSetName = 'Query')][string]$Query,
        [Parameter(Mandatory, Position = 1)][Alias('Name')][string]$MethodName,
        [Parameter(Position = 2)][System.Collections.IDictionary]$Arguments,
        [string]$Namespace = 'root/cimv2', [uint32]$OperationTimeoutSec, [string[]]$ComputerName, [object[]]$CimSession
    )
    process {
        if (-not $PSCmdlet.ShouldProcess("$ClassName$Query$($InputObject.__Path)", $MethodName)) { return }
        try {
            $scope = Get-Scope $Namespace
            switch ($PSCmdlet.ParameterSetName) {
                'Class' { Invoke-Method ([System.Management.ManagementClass]::new($scope, [System.Management.ManagementPath]::new($ClassName), $null)) $MethodName $Arguments }
                'Object' { Invoke-Method ([System.Management.ManagementObject]::new($scope, [System.Management.ManagementPath]::new($InputObject.__Path), $null)) $MethodName $Arguments }
                'Query' { Invoke-Query $Namespace $Query | ForEach-Object { Invoke-Method $_ $MethodName $Arguments } }
            }
        } catch { Write-Error -Message "$($_.Exception.GetBaseException().Message)" -TargetObject $MethodName }
    }
}

# Sessions: this computer only.
function New-CimSession { [CmdletBinding()] param([string[]]$ComputerName = 'localhost', [Parameter(ValueFromRemainingArguments)]$Rest)
    foreach ($c in $ComputerName) { [pscustomobject]@{ Id = 1; Name = 'CimSession1'; ComputerName = $c; Protocol = 'DCOM' } } }
function New-CimSessionOption { [CmdletBinding()] param([Parameter(ValueFromRemainingArguments)]$Rest) [pscustomobject]@{} }
function Get-CimSession { [CmdletBinding()] param([Parameter(ValueFromRemainingArguments)]$Rest) }
function Remove-CimSession { [CmdletBinding()] param([Parameter(ValueFromPipeline, ValueFromRemainingArguments)]$Rest) process { } }

# Windows PowerShell 5.1: gone from PowerShell 7, still used by scripts.
function Get-WmiObject {
    [CmdletBinding(DefaultParameterSetName = 'Class')]
    param(
        [Parameter(Mandatory, Position = 0, ParameterSetName = 'Class')][Alias('ClassName')][string]$Class,
        [Parameter(Position = 1, ParameterSetName = 'Class')][string[]]$Property,
        [Parameter(ParameterSetName = 'Class')][string]$Filter,
        [Parameter(Mandatory, ParameterSetName = 'Query')][string]$Query,
        [Alias('NS')][string]$Namespace = 'root\cimv2',
        [Alias('CN')][string[]]$ComputerName, [pscredential]$Credential, [switch]$EnableAllPrivileges, [switch]$List,
        [switch]$Amended, [switch]$DirectRead, [string]$Locale, [string]$Authority, $Impersonation, $Authentication,
        [switch]$AsJob, [int]$ThrottleLimit
    )
    $q = if ($Query) { $Query } else { Get-QueryText $Class $Filter $Property }
    try { Invoke-Query $Namespace $q }
    catch { Write-Error -Message "$($_.Exception.GetBaseException().Message)" -Category InvalidType -TargetObject $q }
}

function Invoke-WmiMethod {
    [CmdletBinding(SupportsShouldProcess)]
    param(
        [Parameter(Position = 0, ParameterSetName = 'Class', Mandatory)][string]$Class,
        [Parameter(ValueFromPipeline, ParameterSetName = 'Object', Mandatory)][System.Management.ManagementObject]$InputObject,
        [Parameter(ParameterSetName = 'Path', Mandatory)][string]$Path,
        [Parameter(Position = 1, Mandatory)][string]$Name,
        [Parameter(Position = 2)][Alias('Args')][object[]]$ArgumentList,
        [Alias('NS')][string]$Namespace = 'root\cimv2', [string[]]$ComputerName
    )
    process {
        $scope = Get-Scope $Namespace
        $target = if ($InputObject) { $InputObject }
            elseif ($Path) { [System.Management.ManagementObject]::new($scope, [System.Management.ManagementPath]::new($Path), $null) }
            else { [System.Management.ManagementClass]::new($scope, [System.Management.ManagementPath]::new($Class), $null) }
        if (-not $PSCmdlet.ShouldProcess("$target", $Name)) { return }
        $in = $null
        if ($ArgumentList) {
            $in = $target.GetMethodParameters($Name)
            $i = 0
            foreach ($p in $in.Properties) { if ($i -lt $ArgumentList.Count) { $in[$p.Name] = $ArgumentList[$i++] } }
        }
        $target.InvokeMethod($Name, $in, $null)
    }
}

Set-Alias gcim Get-CimInstance; Set-Alias icim Invoke-CimMethod; Set-Alias gcms Get-CimSession
Set-Alias ncms New-CimSession; Set-Alias rcms Remove-CimSession; Set-Alias ncso New-CimSessionOption
Set-Alias gcls Get-CimClass; Set-Alias gwmi Get-WmiObject; Set-Alias iwmi Invoke-WmiMethod
Export-ModuleMember -Function Get-CimInstance, Get-CimClass, Invoke-CimMethod, Get-CimSession, New-CimSession,
    New-CimSessionOption, Remove-CimSession, Get-WmiObject, Invoke-WmiMethod -Alias *
