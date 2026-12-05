<#
.SYNOPSIS
    ReaLingo 凍結當機的事前布防 + 事後採證（这台機器 2026-12-05 起三次 Kernel-Power 41，
    BugcheckCode=0、無 minidump、無 WER 應用程式錯誤紀錄 → 目前没有任何東西能判讀）。

.DESCRIPTION
    三種模式：

    -Setup   （需要系統管理員）開啟會產生證據的開關：
             當機記憶體轉儲（小轉儲）、錯誤發生時顯示參數、NMI 手動觸發、
             WER LocalDumps（任何程序崩潰都留 dmp，含 realingo.exe）。
             這是「下次凍結能拿到 dmp」的必要條件，現在不做就永遠只能猜。

    -Watch   （不必管理員）心跳記錄：每 N 秒把 CPU/記憶體/GPU/溫度/頂部程序寫入檔案。
             整機凍結後重新開機，檔案最後一行就是凍結前最後可見的狀態。
             保持這個視窗開著。

    -Report  （不必管理員，管理員可多讀 WER bucket）採證彙整：
             Kernel-Power 41 細節、WHEA、顯示卡驅動事件、轉儲檔是否存在、
             RAM 模組、分頁檔、VBS、驅動版本日期 → 一份文字報告。

.EXAMPLE
    # 一次（管理員 PowerShell）：
    powershell -ExecutionPolicy Bypass -File scripts\freeze-evidence.ps1 -Mode Setup

    # 平時開著（一般權限）：
    powershell -ExecutionPolicy Bypass -File scripts\freeze-evidence.ps1 -Mode Watch

    # 凍結重開機後：
    powershell -ExecutionPolicy Bypass -File scripts\freeze-evidence.ps1 -Mode Report
#>
[CmdletBinding()]
param(
    [ValidateSet('Setup', 'Watch', 'Report')]
    [string]$Mode = 'Report',
    [int]$IntervalSeconds = 5,
    [string]$OutDir = "$env:USERPROFILE\Desktop\FreezeEvidence",
    [switch]$FullDump
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path $OutDir)) { $null = New-Item -ItemType Directory -Path $OutDir -Force }

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    (New-Object Security.Principal.WindowsPrincipal $id).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Write-Line($path, $text) {
    # 每行立即寫入：凍結發生在兩次 flush 之間時，前一行的資料不會丢。
    Add-Content -Path $path -Value $text -Encoding UTF8
}

# ---------------------------------------------------------------------------
# -Setup：讓下一次凍結留下可判讀的證據
# ---------------------------------------------------------------------------
function Invoke-Setup {
    if (-not (Test-Admin)) {
        Write-Warning '需要系統管理員權限（改 HKLM）。用「系統管理員 PowerShell」重跑 -Mode Setup。'
        return
    }
    $cc = 'HKLM:\SYSTEM\CurrentControlSet\Control\CrashControl'
    if (-not (Test-Path $cc)) { throw "找不到 $cc" }

    # 1) 當機轉儲：小轉儲（minidump）幾乎一定能寫出來；-FullDump 要完整轉儲
    #    （需要分頁檔 >= RAM + 2GB，會檢查後才設定）。
    $dumpType = 3
    if ($FullDump) {
        $ramGB = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
        $pf = Get-CimInstance Win32_PageFileUsage
        $pfGB = if ($pf) { [math]::Round(($pf.AllocatedBaseSize / 1GB), 1) } else { 0 }
        if ($pfGB -ge ($ramGB + 2)) { $dumpType = 1; Write-Host "分頁檔 $pfGB GB 足夠，改用完整轉儲。" }
        else { Write-Warning "分頁檔 $pfGB GB < RAM $ramGB GB + 2GB → 保留小轉儲（crash 時才寫得出來）。" }
    }
    Set-ItemProperty -Path $cc -Name CrashDumpEnabled -Value $dumpType -Type DWord
    # 2) 有 bugcheck 時把停止代碼顯示在螢幕上（这台之前連 BSOD 都沒看到）。
    Set-ItemProperty -Path $cc -Name DisplayParameters -Value 1 -Type DWord
    # 3) 自動重新開機（不自動重開就會卡黑畫面，拿不到轉儲）。
    Set-ItemProperty -Path $cc -Name AutoReboot -Value 1 -Type DWord
    # 4) NMI 開關：凍結時用 i8042prt CrashOnCtrlScroll（筆電多不可用）或
    #    NMI 按鈕/工具手動觸發 bugcheck，才可能產出轉儲。
    Set-ItemProperty -Path $cc -Name NMICrashDump -Value 1 -Type DWord
    $i8042 = 'HKLM:\SYSTEM\CurrentControlSet\Services\i8042prt\Parameters'
    if (Test-Path $i8042) {
        Set-ItemProperty -Path $i8042 -Name CrashOnCtrlScroll -Value 1 -Type DWord
    }

    # 5) WER LocalDumps：任何程序崩潰（含 realingo.exe）都留 .dmp，
    #    不再只有一行事件、內容看不到。
    $ld = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps'
    if (-not (Test-Path $ld)) { $null = New-Item -Path $ld -Force }
    Set-ItemProperty -Path $ld -Name DumpFolder -Value $OutDir -Type ExpandString
    Set-ItemProperty -Path $ld -Name DumpType -Value 2 -Type DWord
    Set-ItemProperty -Path $ld -Name DumpCount -Value 10 -Type DWord
    $app = Join-Path $ld 'realingo.exe'
    if (-not (Test-Path $app)) { $null = New-Item -Path $app -Force }
    Set-ItemProperty -Path $app -Name DumpFolder -Value $OutDir -Type ExpandString
    Set-ItemProperty -Path $app -Name DumpType -Value 2 -Type DWord
    Set-ItemProperty -Path $app -Name DumpCount -Value 10 -Type DWord

    Write-Host ''
    Write-Host '已設定（重開機後生效）：' -ForegroundColor Green
    Write-Host ("  CrashDumpEnabled = {0}  ({1})" -f $dumpType, $(if ($dumpType -eq 1) { '完整轉儲' } else { '小轉儲 / minidump' }))
    Write-Host '  DisplayParameters = 1   AutoReboot = 1   NMICrashDump = 1'
    Write-Host "  WER LocalDumps -> $OutDir (type 2)"
    Write-Host ''
    Write-Host '接著要做：' -ForegroundColor Yellow
    Write-Host '  1. 重開機一次讓設定生效。'
    Write-Host '  2. 平時跑：powershell -File scripts\freeze-evidence.ps1 -Mode Watch'
    Write-Host '  3. 凍結強制關機、重開機後跑：-Mode Report'
    Write-Host '  4. 若出現 dmp：用 WinDbg 的 !analyze -v 判讀（我可以接手）。'
}

# ---------------------------------------------------------------------------
# -Watch：心跳記錄，凍結後看最後一行
# ---------------------------------------------------------------------------
function Invoke-Watch {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $log = Join-Path $OutDir "heartbeat-$stamp.log"
    Write-Host "心跳寫入 $log （每 $IntervalSeconds 秒；Ctrl+C 停止）" -ForegroundColor Green
    $prevRlCpu = $null
    while ($true) {
        $now = Get-Date
        $cpu = '?'
        try {
            $perf = Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction Stop
            $cpu = [int]$perf.PercentProcessorTime
        } catch {
            try { $cpu = (Get-CimInstance Win32_OperatingSystem).LoadPercentage } catch { }
        }
        $os = Get-CimInstance Win32_OperatingSystem
        $freeGB = [math]::Round($os.FreePhysicalMemory / 1MB, 2)
        $up = [math]::Round(((Get-Date) - $os.LastBootUpTime).TotalMinutes, 0)
        $gpu = ''
        $ns = Get-Command nvidia-smi -ErrorAction SilentlyContinue
        if ($ns) {
            try {
                $g = (& nvidia-smi --query-gpu=temperature.gpu,utilization.gpu,memory.used --format=csv,noheader,nounits 2>$null) -join ','
                if ($g) { $gpu = " gpu[$g]" }
            } catch { }
        }
        $thermal = ''
        try {
            $tz = Get-CimInstance -Namespace root/wmi -ClassName MSAcpi_ThermalZoneTemperature -ErrorAction Stop |
                Select-Object -First 1
            if ($tz) { $thermal = (" tzC[{0}]" -f [math]::Round(($tz.CurrentTemperature - 2732) / 10, 1)) }
        } catch { }
        $top = (Get-Process | Sort-Object -Property WorkingSet64 -Descending |
            Select-Object -First 4 | ForEach-Object { ('{0}:{1}MB' -f $_.ProcessName, [math]::Round($_.WorkingSet64 / 1MB)) }) -join ' '
        # ReaLingo 自己在不在？凍結當下有沒有跑，這一行直接回答。
        $rlProc = Get-Process -Name 'realingo' -ErrorAction SilentlyContinue
        if ($rlProc) {
            $ws = [math]::Round(($rlProc | Measure-Object -Property WorkingSet64 -Sum).Sum / 1MB)
            $cs = [math]::Round(($rlProc | Measure-Object -Property CPU -Sum).Sum, 1)
            $rlCpu = if ($null -ne $prevRlCpu) { ('{0}%' -f [math]::Round((($cs - $prevRlCpu) / $IntervalSeconds) * 100)) } else { '-' }
            $prevRlCpu = $cs
            $rl = " realingo:${ws}MB/cpu$rlCpu"
        } else {
            $prevRlCpu = $null
            $rl = ' realingo:NOT-RUNNING'
        }
        Write-Line $log ("{0} | cpu {1}% | free {2}GB | up {3}min{4}{5}{6} | top {7}" -f `
            $now.ToString('yyyy-MM-dd HH:mm:ss'), $cpu, $freeGB, $up, $gpu, $thermal, $rl, $top)
        Start-Sleep -Seconds $IntervalSeconds
    }
}

# ---------------------------------------------------------------------------
# -Report：事後採證
# ---------------------------------------------------------------------------
function Invoke-Report {
    if (-not (Test-Admin)) { Write-Warning '一般權限：WER bucket 內容與部分 WMI 會讀不到，建議用管理員重跑。' }
    $since = (Get-Date).AddDays(-60)
    $lines = New-Object System.Collections.Generic.List[string]
    function Add($t) { $lines.Add($t) }

    Add "=== 凍結採證報告 $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ==="
    Add "電腦: $((Get-CimInstance Win32_ComputerSystem).Manufacturer) $((Get-CimInstance Win32_ComputerSystem).Model)"
    Add "OS: $((Get-CimInstance Win32_OperatingSystem).Caption) $((Get-CimInstance Win32_OperatingSystem).Version) Build $((Get-CimInstance Win32_OperatingSystem).BuildNumber)"

    Add ''
    Add '--- 1) 當機轉儲是否真的存在 ---'
    foreach ($p in @('C:\WINDOWS\MINIDUMP', 'C:\WINDOWS\MEMORY.DMP', $OutDir)) {
        if (Test-Path $p -ErrorAction SilentlyContinue) {
            $items = if ((Get-Item $p).PSIsContainer) { Get-ChildItem $p -File -ErrorAction SilentlyContinue } else { Get-Item $p }
            if ($items) { foreach ($i in $items) { Add ("  {0}  {1:N0} B  {2}" -f $i.FullName, $i.Length, $i.LastWriteTime) } }
            else { Add "  $p (目錄存在但無檔案)" }
        } else { Add "  $p (不存在)" }
    }
    $cc = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CrashControl' -ErrorAction SilentlyContinue
    if ($cc) { Add ("  CrashControl: CrashDumpEnabled={0} AutoReboot={1} NMICrashDump={2} DisplayParameters={3}" -f $cc.CrashDumpEnabled, $cc.AutoReboot, $cc.NMICrashDump, $cc.DisplayParameters) }

    Add ''
    Add '--- 2) Kernel-Power 41（未經判定的重新開機）---'
    $kp = Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Microsoft-Windows-Kernel-Power'; Id = 41; StartTime = $since } -ErrorAction SilentlyContinue
    if (-not $kp) { Add '  （無）' }
    foreach ($e in $kp) {
        $v = @{}
        try { for ($i = 0; $i -lt $e.Properties.Count; $i++) { $v[$i] = $e.Properties[$i].Value } } catch { }
        Add ("  {0}  BugcheckCode={1} PowerButton={2} BootMode={3} ShutdownExpect={4} PPI=({5},{6}) SleepInProgress={7}" -f `
            $e.TimeCreated, $v[6], $v[9], $v[5], $v[13], $v[14], $v[15], $v[16])
    }

    Add ''
    Add '--- 3) 重新開機時間點（Kernel-General 12）---'
    Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Microsoft-Windows-Kernel-General'; Id = 12; StartTime = $since } -ErrorAction SilentlyContinue |
        ForEach-Object { Add ("  {0}" -f $_.TimeCreated) }

    Add ''
    Add '--- 4) WER 報告（含 bucket）---'
    $rep = @()
    foreach ($d in @("$env:ProgramData\Microsoft\Windows\WER\ReportArchive", "$env:ProgramData\Microsoft\Windows\WER\ReportQueue", "$env:LOCALAPPDATA\Microsoft\Windows\WER\ReportArchive", "$env:LOCALAPPDATA\Microsoft\Windows\WER\ReportQueue")) {
        if (-not (Test-Path $d -ErrorAction SilentlyContinue)) { continue }
        $scope = if ($d -like '*LOCALAPPDATA*') { 'user' } else { 'machine' }
        try {
            foreach ($sub in (Get-ChildItem $d -Directory -ErrorAction Stop)) {
                $bucket = ''
                try {
                    $wer = Join-Path $sub.FullName 'Report.wer'
                    if (Test-Path $wer -ErrorAction SilentlyContinue) {
                        $m = Select-String -Path $wer -Pattern '^(Bucket|AppName|AppPath|ModName|ExceptionCode|ProblemSignature1)=' -ErrorAction SilentlyContinue
                        if ($m) { $bucket = (($m | ForEach-Object { $_.Line.Trim() }) -join ' ; ') }
                    }
                } catch { $bucket = '(Report.wer 需要管理員)' }
                $rep += [pscustomobject]@{ Time = $sub.CreationTime; Name = $sub.Name; Scope = $scope; Bucket = $bucket }
            }
        } catch { Add "  $d （清單需要管理員）" }
    }
    # 與整機凍結/驅動重置相關的 bucket 一律完整列出，這才是判讀關鍵。
    $key = @($rep | Where-Object { $_.Name -match '^(Kernel_|LiveKernel|BlueScreen|AppHang|BCCEXT)' } |
        Sort-Object Time -Descending | Select-Object -First 25)
    Add '  * 當機 / 驅動重置相關 bucket（判讀關鍵）:'
    if (-not $key) { Add '    (無)' }
    foreach ($r in $key) {
        Add ("    {0} [{1}] {2}" -f $r.Time, $r.Scope, $r.Name)
        if ($r.Bucket) { Add ("      {0}" -f $r.Bucket) }
    }
    Add '  * 其他 bucket（計數 / 最近一次）:'
    $rep | Where-Object { $key -notcontains $_ } |
        Group-Object { (($_.Name -split '_')[0..1] -join '_') } |
        Sort-Object Count -Descending | ForEach-Object {
            Add ("    {0,4} x {1}  最近 {2}" -f $_.Count, $_.Name, (($_.Group | Sort-Object Time -Descending | Select-Object -First 1).Time))
        }

    Add ''
    Add '--- 5) 硬體 / 驅動層事件 ---'
    foreach ($p in @('Microsoft-Windows-WHEA-Logger', 'WHEA-Logger', 'volmgr', 'volmgrx', 'disk', 'Ntfs', 'storahci', 'nvlddmkm', 'igfx', 'igdkmd', 'Display', 'e1iexpress', 'rt640x64', 'BthAVCP', 'user32', 'Application Error', 'Application Hang')) {
        $evs = @()
        try {
            $evs = Get-WinEvent -FilterHashtable @{ ProviderName = $p; StartTime = $since } -ErrorAction SilentlyContinue |
                Select-Object -First 8
        } catch { }
        # 舊式（non-ETW）來源用 ProviderName 查詢會報 "The parameter is incorrect"，
        # 改用 LogName + Id 再抓一次。
        if (-not $evs) {
            $legacy = @{
                'Application Error' = @{ LogName = 'Application'; Id = 1000 }
                'Application Hang'  = @{ LogName = 'Application'; Id = 1002 }
                'WHEA-Logger'       = @{ LogName = 'System'; Id = @(17, 18, 19) }
            }
            if ($legacy.ContainsKey($p)) {
                $ht = $legacy[$p]; $ht.StartTime = $since
                try {
                    $evs = Get-WinEvent -FilterHashtable $ht -ErrorAction SilentlyContinue |
                        Select-Object -First 8
                } catch { }
            }
        }
        foreach ($e in $evs) {
            $msg = ''
            if ($e.Message) { $msg = ($e.Message -split "`r?`n")[0] }
            Add ("  {0} [{1}/{2}] {3}" -f $e.TimeCreated, $e.ProviderName, $e.Id, $msg)
        }
    }

    Add ''
    Add '--- 6) 記憶體模組（混條/XMP 檢查）---'
    Get-CimInstance Win32_PhysicalMemory -ErrorAction SilentlyContinue | ForEach-Object {
        Add ("  {0} {1:N0}GB slot={2} speed={3}MT/s config={4}SN={5}" -f $_.Manufacturer, ($_.Capacity / 1GB), $_.DeviceLocator, $_.Speed, $_.ConfiguredClockSpeed, $_.SerialNumber)
    }
    $pfu = Get-CimInstance Win32_PageFileUsage -ErrorAction SilentlyContinue
    if ($pfu) { foreach ($p in $pfu) { Add ("  分頁檔: {0} 已配置 {1:N0}MB 使用 {2:N0}MB" -f $p.Name, $p.AllocatedBaseSize, $p.CurrentUsage) } }
    else { Add '  分頁檔: 未回報（系統管理或需要管理員）' }

    Add ''
    Add '--- 6b) 儲存裝置健康（追查 disk/11 "controller error"）---'
    try {
        Get-PhysicalDisk -ErrorAction Stop | ForEach-Object {
            Add ("  實體碟 #{0} {1} {2} health={3} usage={4} {5:N0}GB" -f $_.DeviceId, $_.FriendlyName, $_.MediaType, $_.HealthStatus, $_.Usage, ($_.Size / 1GB))
        }
        Get-Partition -ErrorAction Stop | Where-Object { $_.DriveLetter } | ForEach-Object {
            Add ("  磁碟 #{0} (Harddisk{0}) 含磁碟機 {1}:" -f $_.DiskNumber, $_.DriveLetter)
        }
    } catch { Add "  （Get-PhysicalDisk / Get-Partition 需要管理員：$($_.Exception.Message)）" }
    Get-CimInstance Win32_DiskDrive -ErrorAction SilentlyContinue | ForEach-Object {
        Add ("  {0}  {1}  {2:N0}GB  status={3}" -f $_.DeviceID, $_.Model, ($_.Size / 1GB), $_.Status)
    }
    try {
        $smart = Get-PhysicalDisk -ErrorAction Stop | Where-Object { $_.HealthStatus -ne 'Healthy' }
        if ($smart) { foreach ($s in $smart) { Add ("  !! 健康狀態異常: {0} = {1}" -f $s.FriendlyName, $s.HealthStatus) } }
        else { Add '  所有實體碟 Storage Health = Healthy' }
    } catch { }

    Add ''
    Add '--- 7) 顯示卡驅動 ---'
    Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | ForEach-Object {
        Add ("  {0}  driver={1} dated {2}" -f $_.Name, $_.DriverVersion, $_.DriverDate)
    }
    $pnps = Get-CimInstance Win32_PnPSignedDriver -ErrorAction SilentlyContinue |
        Where-Object { $_.DeviceName -match 'NVIDIA|Intel|Realtek|AMD' -and $_.DriverDate } |
        Sort-Object DriverDate -Descending | Select-Object -First 12
    foreach ($d in $pnps) { Add ("  {0,-46} {1,-22} {2}" -f $d.DeviceName, $d.DriverVersion, $d.DriverDate) }

    Add ''
    Add '--- 8) 虛擬化 / VBS（與舊顯示卡驅動的已知衝突面）---'
    try {
        $dg = Get-CimInstance -Namespace root\Microsoft\Windows\DeviceGuard -ClassName Win32_DeviceGuard -ErrorAction Stop
        Add ("  VBS 執行中: {0}   Hypervisor: {1}   UEFI lock: {2}" -f ($dg.VirtualizationBasedSecurityStatus), $dg.InstanceShutdownStatusMessage, $dg.SecurityServicesRunning)
    } catch { Add "  （讀不到 DeviceGuard，需要管理員）" }
    if (Get-Command Get-BitLockerVolume -ErrorAction SilentlyContinue) {
        $bl = Get-BitLockerVolume -MountPoint 'C:' -ErrorAction SilentlyContinue | Select-Object -First 1
        Add ("  BitLocker: {0}" -f $bl.ProtectionStatus)
    } else { Add '  BitLocker: （此 SKU 查不到）' }

    Add ''
    Add '--- 9) 與凍結時間點相近的 ReaLingo 活動 ---'
    $appData = Join-Path $env:APPDATA 'com.nosugark.realingo'
    foreach ($f in @('panic.log', 'settings.json')) {
        $fi = Join-Path $appData $f
        if (Test-Path $fi) { $i = Get-Item $fi; Add ("  {0}  {1:N0}B  {2}" -f $i.FullName, $i.Length, $i.LastWriteTime) }
        else { Add "  $f 不存在" }
    }
    if (Test-Path (Join-Path $appData 'history')) {
        Get-ChildItem (Join-Path $appData 'history') -File -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 6 |
            ForEach-Object { Add ("  {0}  {1:N0}B  {2}" -f $_.Name, $_.Length, $_.LastWriteTime) }
    }

    $report = Join-Path $OutDir ("freeze-report-{0}.txt" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
    Set-Content -Path $report -Value $lines -Encoding UTF8
    Write-Host ''
    Write-Host "報告已寫入: $report" -ForegroundColor Green
    Write-Host '把這個檔案給我，我據此判斷是驅動、記憶體、還是溫度/電源。'
}

switch ($Mode) {
    'Setup' { Invoke-Setup }
    'Watch' { Invoke-Watch }
    'Report' { Invoke-Report }
}
