using DriverUpdater.Inventory;

namespace DriverUpdater.Updates;

internal static class DriverMatching
{
    internal static readonly Guid FirmwareClassGuid = new("f2e7dd72-6468-4e36-b6f1-6488f42c1b52");

    internal static bool IsFirmware(string? driverClass, string? hardwareId) =>
        string.Equals(driverClass, "Firmware", StringComparison.OrdinalIgnoreCase) ||
        hardwareId?.StartsWith(@"UEFI\", StringComparison.OrdinalIgnoreCase) == true;

    internal static DriverCandidateMatch? Find(
        DeviceSnapshot device, string? driverHardwareId, IReadOnlyList<string> driverCompatibleIds)
    {
        if (!device.IsPresent || device.ClassGuid == FirmwareClassGuid)
            return null;

        if (!string.IsNullOrWhiteSpace(driverHardwareId))
        {
            if (device.HardwareIds.Contains(driverHardwareId, StringComparer.OrdinalIgnoreCase))
                return new(device.InstanceId, device.Name, driverHardwareId, DriverCandidateMatchKind.HardwareId);

            if (device.CompatibleIds.Contains(driverHardwareId, StringComparer.OrdinalIgnoreCase))
                return new(device.InstanceId, device.Name, driverHardwareId, DriverCandidateMatchKind.CompatibleId);
        }

        foreach (var compatibleId in driverCompatibleIds)
        {
            if (!string.IsNullOrWhiteSpace(compatibleId) &&
                (device.HardwareIds.Contains(compatibleId, StringComparer.OrdinalIgnoreCase) ||
                 device.CompatibleIds.Contains(compatibleId, StringComparer.OrdinalIgnoreCase)))
            {
                return new(device.InstanceId, device.Name, compatibleId, DriverCandidateMatchKind.CompatibleId);
            }
        }

        return null;
    }
}
