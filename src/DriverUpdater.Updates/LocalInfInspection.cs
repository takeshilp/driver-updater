using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using DriverUpdater.Inventory;
using static DriverUpdater.Inventory.SetupApi;

namespace DriverUpdater.Updates;

public sealed class LocalInfInspection
{
    public IReadOnlyList<DriverCandidate> Inspect(
        string infPath, InventorySnapshot snapshot, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(snapshot);
        cancellationToken.ThrowIfCancellationRequested();
        var path = GetLocalInfPath(infPath);
        var driverClass = new StringBuilder(256);
        ThrowIfFalse(InfApi.SetupDiGetINFClassW(path, out var driverClassGuid, driverClass,
            (uint)driverClass.Capacity, out _));
        var className = driverClass.ToString();
        if (driverClassGuid == DriverMatching.FirmwareClassGuid || DriverMatching.IsFirmware(className, null))
            throw new NotSupportedException("Firmware packages are outside the driver update workflow.");

        using var set = InfApi.SetupDiCreateDeviceInfoList(0, 0);
        ThrowIfFalse(!set.IsInvalid);
        var candidates = new Dictionary<DriverMetadata, List<DriverCandidateMatch>>();
        foreach (var device in snapshot.Devices)
        {
            cancellationToken.ThrowIfCancellationRequested();
            if (!device.IsPresent || device.ClassGuid == DriverMatching.FirmwareClassGuid)
                continue;

            var info = DeviceInfo.Create();
            if (!InfApi.SetupDiOpenDeviceInfoW(set, device.InstanceId, 0, 0, ref info))
            {
                var error = Marshal.GetLastPInvokeError();
                if (error is NotFound or NoSuchDevice)
                    continue;

                throw new Win32Exception(error);
            }

            ReadCompatibleDrivers(set, info, device, path, candidates, cancellationToken);
        }

        return candidates.Select(pair => new DriverCandidate(
            DriverCandidateSource.LocalInf, pair.Key.Description, pair.Key.Provider, pair.Key.Version,
            pair.Key.Date, className, null, pair.Value.AsReadOnly())).ToArray();
    }

    private static void ReadCompatibleDrivers(DeviceSet set, DeviceInfo info, DeviceSnapshot device,
        string path, Dictionary<DriverMetadata, List<DriverCandidateMatch>> candidates,
        CancellationToken cancellationToken)
    {
        var parameters = InfApi.DeviceInstallParameters.Create();
        ThrowIfFalse(InfApi.SetupDiGetDeviceInstallParamsW(set, in info, ref parameters));
        parameters.Flags |= InfApi.EnumSingleInf | InfApi.QuietInstall;
        parameters.DriverPath = path;
        ThrowIfFalse(InfApi.SetupDiSetDeviceInstallParamsW(set, in info, in parameters));

        // This only builds a list associated with the local SetupAPI handle.
        if (!InfApi.SetupDiBuildDriverInfoList(set, in info, InfApi.CompatibleDriver))
        {
            var error = Marshal.GetLastPInvokeError();
            if (error is InfApi.NoCompatibleDrivers or NoSuchDevice)
                return;

            throw new Win32Exception(error);
        }

        try
        {
            for (uint index = 0; ; index++)
            {
                cancellationToken.ThrowIfCancellationRequested();
                var driver = InfApi.DriverInfo.Create();
                if (!InfApi.SetupDiEnumDriverInfoW(set, in info, InfApi.CompatibleDriver, index, ref driver))
                {
                    var error = Marshal.GetLastPInvokeError();
                    if (error == NoMoreItems)
                        break;

                    throw new Win32Exception(error);
                }

                var identities = ReadDriverIdentities(set, info, driver);
                var match = DriverMatching.Find(device, identities.HardwareId, identities.CompatibleIds)
                    ?? new DriverCandidateMatch(device.InstanceId, device.Name, string.Empty,
                        DriverCandidateMatchKind.WindowsMatch);
                var metadata = DriverMetadata.From(driver);
                if (!candidates.TryGetValue(metadata, out var matches))
                {
                    matches = [];
                    candidates.Add(metadata, matches);
                }

                var existing = matches.FindIndex(item =>
                    string.Equals(item.InstanceId, match.InstanceId, StringComparison.OrdinalIgnoreCase));
                if (existing < 0)
                    matches.Add(match);
                else if (match.Kind < matches[existing].Kind)
                    matches[existing] = match;
            }
        }
        finally
        {
            InfApi.SetupDiDestroyDriverInfoList(set, in info, InfApi.CompatibleDriver);
        }
    }

    private static (string? HardwareId, string[] CompatibleIds) ReadDriverIdentities(
        DeviceSet set, DeviceInfo info, InfApi.DriverInfo driver)
    {
        _ = InfApi.SetupDiGetDriverInfoDetailW(set, in info, in driver, 0, 0, out uint size);
        if (size < InfApi.DriverDetail.Size || size > 65536)
            return (null, []);

        var buffer = Marshal.AllocHGlobal((int)size);
        try
        {
            Marshal.WriteInt32(buffer, (int)InfApi.DriverDetail.Size);
            if (!InfApi.SetupDiGetDriverInfoDetailW(set, in info, in driver, buffer, size, out uint written)
                || written > size || written < InfApi.DriverDetail.IdOffset)
            {
                return (null, []);
            }

            var ids = Marshal.PtrToStringUni(buffer + InfApi.DriverDetail.IdOffset,
                (int)(written - InfApi.DriverDetail.IdOffset) / sizeof(char))!;
            int offset = Marshal.ReadInt32(buffer, InfApi.DriverDetail.CompatibleOffset);
            int length = Marshal.ReadInt32(buffer, InfApi.DriverDetail.CompatibleLength);
            var hardware = offset > 1 && offset <= ids.Length ? ids[..offset].TrimEnd('\0') : null;
            var compatible = offset >= 0 && length > 0 && offset <= ids.Length && length <= ids.Length - offset
                ? ids.Substring(offset, length).Split('\0', StringSplitOptions.RemoveEmptyEntries)
                : [];
            return (hardware, compatible);
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    private static string GetLocalInfPath(string infPath)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(infPath);
        var path = Path.GetFullPath(infPath);
        if (!string.Equals(Path.GetExtension(path), ".inf", StringComparison.OrdinalIgnoreCase) ||
            path.Length >= InfApi.MaxPath || Path.GetPathRoot(path) is not { Length: 3 } root ||
            root[1] != ':' || new DriveInfo(root).DriveType == DriveType.Network)
        {
            throw new ArgumentException("Select a local INF file with a path shorter than 260 characters.", nameof(infPath));
        }

        if (!File.Exists(path))
            throw new FileNotFoundException("The INF file does not exist or is inaccessible.", path);

        return path;
    }

    private static void ThrowIfFalse(bool result)
    {
        if (!result)
            throw new Win32Exception(Marshal.GetLastPInvokeError());
    }

    private sealed record DriverMetadata(string Description, string Provider, string Version, DateTime? Date)
    {
        internal static DriverMetadata From(InfApi.DriverInfo driver)
        {
            var version = driver.Version;
            var formattedVersion =
                $"{version >> 48}.{(version >> 32) & 0xffff}.{(version >> 16) & 0xffff}.{version & 0xffff}";
            var timestamp = ((long)driver.DateHigh << 32) | driver.DateLow;
            DateTime? date = timestamp > 0 && timestamp <= DateTime.MaxValue.ToFileTimeUtc()
                ? DateTime.FromFileTimeUtc(timestamp)
                : null;
            return new DriverMetadata(driver.Description, driver.Provider, formattedVersion, date);
        }
    }
}
