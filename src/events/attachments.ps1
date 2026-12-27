# Diagnostic context only. Never install a driver, enable a log or access devices.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$range = "TimeCreated[@SystemTime >= '$env:DD_FROM' and @SystemTime <= '$env:DD_TO']"
function Read-Channel([string]$name, [string]$ids, [int]$limit, [string[]]$fields) {
    try {
        $filter = "*[System[$range and ($ids)]]"
        $query = [System.Diagnostics.Eventing.Reader.EventLogQuery]::new(
            $name, [System.Diagnostics.Eventing.Reader.PathType]::LogName, $filter)
        $reader = [System.Diagnostics.Eventing.Reader.EventLogReader]::new($query)
        $rows = [Collections.Generic.List[object]]::new()
        try {
            while ($null -ne ($entry = $reader.ReadEvent())) {
                try {
                    if ($rows.Count -ge $limit) { return @{error='limit'} }
                    $data = @{}
                    $xml = [xml]$entry.ToXml()
                    foreach ($n in $xml.GetElementsByTagName('Data')) {
                        $key = $n.GetAttribute('Name')
                        if ($key -in $fields -and $n.InnerText.Length -le 256) {
                            $data[$key] = $n.InnerText
                        }
                    }
                    $rows.Add(@{record=$entry.RecordId; id=$entry.Id;
                        time=$entry.TimeCreated.ToFileTimeUtc(); fields=$data})
                } finally { $entry.Dispose() }
            }
        } finally { $reader.Dispose() }
        return @{rows=$rows.ToArray()}
    } catch { return @{error='unavailable'} }
}
@{
    partitions=Read-Channel 'Microsoft-Windows-Partition/Diagnostic' 'EventID=1006' 512 @(
        'DiskNumber','Adapter','BusType','ParentId','Manufacturer','Model','Capacity','OfflineReason')
    devices=Read-Channel 'Microsoft-Windows-Kernel-PnP/Configuration' 'EventID=400 or EventID=410 or EventID=420' 4096 @(
        'DeviceInstanceId','ParentDeviceInstanceId','ServiceName','DriverName','Status')
    storage=Read-Channel 'Microsoft-Windows-Storage-ClassPnP/Operational' 'EventID=501 or EventID=503 or EventID=506 or EventID=507' 1024 @(
        'DeviceNumber','Model')
    boots=Read-Channel 'System' "EventID=12 and Provider[@Name='Microsoft-Windows-Kernel-General']" 512 @()
} | ConvertTo-Json -Compress -Depth 6
