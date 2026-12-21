# Rust CLI 的 JSON 协议是 UTF-8；不依赖启动它的控制台或 Windows 默认代码页。
function Invoke-AgendaCliRead($Cli,[string[]]$Arguments) {
    if ($Cli -is [scriptblock] -or [IO.Path]::GetExtension([string]$Cli) -ieq '.ps1') {
        # 保留合成回归使用的 PowerShell 假 CLI，不把脚本当成原生可执行文件。
        $records=@(& $Cli @Arguments 2>&1)
        $exitCode=$LASTEXITCODE
        return [pscustomobject]@{
            exit_code=$exitCode
            stdout=(@($records | Where-Object {$_ -isnot [Management.Automation.ErrorRecord]}) -join [Environment]::NewLine)
            stderr=(@($records | Where-Object {$_ -is [Management.Automation.ErrorRecord]}) -join [Environment]::NewLine)
        }
    }
    $encoding=[Text.UTF8Encoding]::new($false,$true)
    $start=[Diagnostics.ProcessStartInfo]::new([string]$Cli)
    $start.UseShellExecute=$false
    $start.CreateNoWindow=$true
    $start.RedirectStandardOutput=$true
    $start.RedirectStandardError=$true
    $start.StandardOutputEncoding=$encoding
    $start.StandardErrorEncoding=$encoding
    foreach($argument in $Arguments){$start.ArgumentList.Add($argument)}
    $process=[Diagnostics.Process]::Start($start)
    try {
        $stdout=$process.StandardOutput.ReadToEndAsync()
        $stderr=$process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        [pscustomobject]@{exit_code=$process.ExitCode;stdout=$stdout.GetAwaiter().GetResult();stderr=$stderr.GetAwaiter().GetResult()}
    } finally {$process.Dispose()}
}
