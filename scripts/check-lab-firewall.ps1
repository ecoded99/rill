[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$HostExecutable,
    [string]$ShaperExecutable
)

$ErrorActionPreference = 'Stop'
$hostPath = (Resolve-Path -LiteralPath $HostExecutable).ProviderPath
$shaperPath = if ($ShaperExecutable) { (Resolve-Path -LiteralPath $ShaperExecutable).ProviderPath }
$profileBits = @{ Domain = 1; Private = 2; Public = 4 }
$policy = New-Object -ComObject HNetCfg.FwPolicy2
$active = $policy.CurrentProfileTypes
$profiles = @(Get-NetFirewallProfile -PolicyStore ActiveStore | Where-Object {
    $_.Enabled -ne 'False' -and ($active -band $profileBits[$_.Name])
})
if (!$profiles) { return }

# ICE chooses its listening addresses and ports at runtime. Require coverage
# across the active profiles before launching a binary that can gather ICE.
$paths = @($hostPath, $shaperPath) | Where-Object { $_ } | Select-Object -Unique
$programsByRule = @{}
Get-NetFirewallApplicationFilter -PolicyStore ActiveStore | ForEach-Object {
    $program = [Environment]::ExpandEnvironmentVariables($_.Program)
    if ($program -in $paths) { $programsByRule[$_.InstanceID] = $program }
}
# An associated-rule query defaults to PersistentStore and omits enforcement status.
$rules = if ($programsByRule.Count) {
    Get-NetFirewallRule -PolicyStore ActiveStore -Name @($programsByRule.Keys)
}
$allows = @{}
foreach ($rule in $rules) {
    $program = $programsByRule[$rule.Name]
    if (!$program -or $rule.Enabled -ne 'True' -or $rule.Direction -ne 'Inbound' -or $rule.Action -ne 'Allow' -or
        'Enforced' -notin $rule.EnforcementStatus) { continue }

    $port = $rule | Get-NetFirewallPortFilter
    if ($port.LocalPort -ne 'Any' -or $port.RemotePort -ne 'Any') { continue }
    $address = $rule | Get-NetFirewallAddressFilter
    if ($address.LocalAddress -ne 'Any' -or $address.RemoteAddress -ne 'Any' -or
        ($rule | Get-NetFirewallServiceFilter).Service -ne 'Any' -or
        ($rule | Get-NetFirewallInterfaceFilter).InterfaceAlias -ne 'Any' -or
        ($rule | Get-NetFirewallInterfaceTypeFilter).InterfaceType -ne 'Any') { continue }
    $security = $rule | Get-NetFirewallSecurityFilter
    if ($security.Authentication -ne 'NotRequired' -or $security.Encryption -ne 'NotRequired' -or
        $security.LocalUser -ne 'Any' -or $security.RemoteUser -ne 'Any' -or
        $security.RemoteMachine -ne 'Any') { continue }

    $ruleProfiles = "$($rule.Profile)" -split ',\s*'
    foreach ($profile in $profiles) {
        if ($profile.AllowInboundRules -eq 'False' -or
            ($profile.AllowLocalFirewallRules -eq 'False' -and $rule.PolicyStoreSourceType -eq 'Local') -or
            ('Any' -notin $ruleProfiles -and $profile.Name -notin $ruleProfiles)) { continue }
        foreach ($protocol in 'TCP', 'UDP') {
            if ($port.Protocol -in @('Any', $protocol)) {
                $allows["$program|$($profile.Name)|$protocol"] = $true
            }
        }
    }
}

$missing = foreach ($program in $paths) {
    $protocols = if ($program -eq $hostPath) { 'TCP', 'UDP' } else { 'UDP' }
    foreach ($profile in $profiles) {
        foreach ($protocol in $protocols) {
            if (!$allows["$program|$($profile.Name)|$protocol"]) {
                "  $program ($($profile.Name) inbound $protocol)"
            }
        }
    }
}
if ($missing) {
    [Console]::Error.WriteLine("Windows Firewall preflight stopped the launch. Missing existing application allow coverage for:")
    [Console]::Error.WriteLine($missing -join [Environment]::NewLine)
    [Console]::Error.WriteLine("Use an already-approved executable path on this test machine.")
    exit 1
}
