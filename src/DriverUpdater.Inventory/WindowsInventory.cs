using System.Buffers.Binary;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32;
using static DriverUpdater.Inventory.SetupApi;

namespace DriverUpdater.Inventory;

public sealed class WindowsInventory
{
    private static readonly Guid DeviceProperties = new("a45c254e-df1c-4efd-8020-67d146a850e0");
    private static readonly Guid DeviceStatusProperties = new("4340a6c5-93fa-4706-972c-7b648008a5a7");
    private static readonly Guid DriverProperties = new("a8b865dd-2e3d-4094-ad97-e593a70c75d6");

    private static readonly PropertyKey DescriptionKey = new(DeviceProperties, 2);
    private static readonly PropertyKey HardwareIdsKey = new(DeviceProperties, 3);
    private static readonly PropertyKey CompatibleIdsKey = new(DeviceProperties, 4);
    private static readonly PropertyKey ServiceKey = new(DeviceProperties, 6);
    private static readonly PropertyKey ClassKey = new(DeviceProperties, 9);
    private static readonly PropertyKey ManufacturerKey = new(DeviceProperties, 13);
    private static readonly PropertyKey FriendlyNameKey = new(DeviceProperties, 14);
    private static readonly PropertyKey ProblemCodeKey = new(DeviceStatusProperties, 3);
    private static readonly PropertyKey ParentKey = new(DeviceStatusProperties, 8);
    private static readonly PropertyKey DriverDateKey = new(DriverProperties, 2);
    private static readonly PropertyKey DriverVersionKey = new(DriverProperties, 3);
    private static readonly PropertyKey DriverInfPathKey = new(DriverProperties, 5);
    private static readonly PropertyKey DriverProviderKey = new(DriverProperties, 9);
    private static readonly PropertyKey IsPresentKey = new(new("540b947e-8b40-45bc-a8a2-6a0b894cbda2"), 5);

    public InventorySnapshot Scan(CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        if (!OperatingSystem.IsWindowsVersionAtLeast(10) ||
            RuntimeInformation.OSArchitecture != Architecture.X64)
        {
            throw new PlatformNotSupportedException("Windows 10/11 x64 is required.");
        }

        var devices = new List<DeviceSnapshot>();
        HashSet<string>? presentIds = null;
        using var deviceSet = OpenDeviceSet(AllClasses);
        foreach (var info in Enumerate(deviceSet, cancellationToken))
        {
            var instanceId = ReadInstanceId(deviceSet, info);
            if (instanceId is null)
                continue;

            var properties = new DevicePropertiesReader(deviceSet, info);
            var isPresent = properties.ReadBoolean(IsPresentKey)
                ?? (presentIds ??= ReadPresentIds(cancellationToken)).Contains(instanceId);
            var problemCode = properties.ReadUInt32(ProblemCodeKey);
            if (problemCode is null && isPresent &&
                CM_Get_DevNode_Status(out _, out var cmProblem, info.DevInst, 0) == 0)
            {
                problemCode = cmProblem;
            }

            devices.Add(new DeviceSnapshot(
                instanceId,
                properties.ReadString(FriendlyNameKey) ?? properties.ReadString(DescriptionKey) ?? instanceId,
                properties.ReadString(ClassKey) ?? string.Empty,
                info.ClassGuid,
                properties.ReadString(ManufacturerKey),
                properties.ReadString(DriverProviderKey),
                properties.ReadString(DriverVersionKey),
                properties.ReadFileTime(DriverDateKey),
                properties.ReadString(DriverInfPathKey),
                properties.ReadStringList(HardwareIdsKey),
                properties.ReadStringList(CompatibleIdsKey),
                isPresent,
                problemCode,
                properties.ReadString(ParentKey))
            {
                Service = properties.ReadString(ServiceKey)
            });
        }

        return new InventorySnapshot(ReadComputerProfile(), devices.AsReadOnly(), DateTimeOffset.UtcNow);
    }

    private static DeviceSet OpenDeviceSet(uint flags)
    {
        var set = SetupDiGetClassDevsW(0, 0, 0, flags);
        if (set.IsInvalid)
        {
            var error = Marshal.GetLastPInvokeError();
            set.Dispose();
            throw new Win32Exception(error);
        }

        return set;
    }

    private static IEnumerable<DeviceInfo> Enumerate(DeviceSet deviceSet, CancellationToken cancellationToken)
    {
        for (uint index = 0; ; index++)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var info = DeviceInfo.Create();
            if (SetupDiEnumDeviceInfo(deviceSet, index, ref info))
            {
                yield return info;
                continue;
            }

            var error = Marshal.GetLastPInvokeError();
            if (error != NoMoreItems)
                throw new Win32Exception(error);

            yield break;
        }
    }

    private static HashSet<string> ReadPresentIds(CancellationToken cancellationToken)
    {
        using var deviceSet = OpenDeviceSet(AllClasses | Present);
        var ids = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var info in Enumerate(deviceSet, cancellationToken))
        {
            if (ReadInstanceId(deviceSet, info) is { } id)
                ids.Add(id);
        }

        return ids;
    }

    private static string? ReadInstanceId(DeviceSet deviceSet, DeviceInfo info)
    {
        const int maxDeviceIdLength = 200;
        var id = new StringBuilder(maxDeviceIdLength);
        if (SetupDiGetDeviceInstanceIdW(deviceSet, in info, id, (uint)id.Capacity, out _))
            return id.ToString();

        var error = Marshal.GetLastPInvokeError();
        if (error is NoSuchDevice or NotFound)
            return null;

        throw new Win32Exception(error);
    }

    private static ComputerProfile ReadComputerProfile()
    {
        using var bios = Registry.LocalMachine.OpenSubKey(@"HARDWARE\DESCRIPTION\System\BIOS");
        var version = Environment.OSVersion.Version;
        var windowsName = version.Build >= 22000 ? "Windows 11" : "Windows 10";
        return new ComputerProfile(
            bios?.GetValue("SystemManufacturer") as string,
            bios?.GetValue("SystemProductName") as string,
            bios?.GetValue("SystemSKU") as string,
            $"{windowsName} ({version})",
            RuntimeInformation.OSArchitecture.ToString());
    }

    private sealed class DevicePropertiesReader(DeviceSet set, DeviceInfo info)
    {
        private const uint StringType = 0x12;
        private const uint StringListType = 0x2012;
        private const uint FileTimeType = 0x10;
        private const uint UInt32Type = 0x07;
        private const uint BooleanType = 0x11;

        public string? ReadString(PropertyKey key)
        {
            var bytes = Read(key, StringType);
            if (bytes is null || bytes.Length % 2 != 0)
                return null;

            var text = Encoding.Unicode.GetString(bytes).TrimEnd('\0');
            return string.IsNullOrWhiteSpace(text) ? null : text;
        }

        public IReadOnlyList<string> ReadStringList(PropertyKey key)
        {
            var bytes = Read(key, StringListType);
            if (bytes is null || bytes.Length % 2 != 0)
                return Array.Empty<string>();

            return Array.AsReadOnly(Encoding.Unicode.GetString(bytes)
                .Split('\0', StringSplitOptions.RemoveEmptyEntries));
        }

        public uint? ReadUInt32(PropertyKey key) => Read(key, UInt32Type) is { Length: 4 } bytes
            ? BinaryPrimitives.ReadUInt32LittleEndian(bytes)
            : null;

        public bool? ReadBoolean(PropertyKey key) => Read(key, BooleanType) is { Length: 1 } bytes
            ? bytes[0] != 0
            : null;

        public DateTime? ReadFileTime(PropertyKey key)
        {
            if (Read(key, FileTimeType) is not { Length: 8 } bytes)
                return null;

            var timestamp = BinaryPrimitives.ReadInt64LittleEndian(bytes);
            return timestamp > 0 && timestamp <= DateTime.MaxValue.ToFileTimeUtc()
                ? DateTime.FromFileTimeUtc(timestamp)
                : null;
        }

        private byte[]? Read(PropertyKey key, uint expectedType)
        {
            if (SetupDiGetDevicePropertyW(set, in info, in key, out _, null, 0, out var size, 0))
                return null;

            var error = Marshal.GetLastPInvokeError();
            if (error != InsufficientBuffer)
                return HandleUnavailableProperty(error);

            // A device can change or disappear between the size query and the read.
            for (var attempt = 0; attempt < 3 && size is > 0 and <= 65536; attempt++)
            {
                var buffer = new byte[size];
                if (SetupDiGetDevicePropertyW(set, in info, in key, out var type, buffer,
                    (uint)buffer.Length, out size, 0))
                {
                    return type == expectedType && size <= buffer.Length
                        ? buffer.AsSpan(0, (int)size).ToArray()
                        : null;
                }

                error = Marshal.GetLastPInvokeError();
                if (error != InsufficientBuffer)
                    return HandleUnavailableProperty(error);
            }

            return null;
        }

        private static byte[]? HandleUnavailableProperty(int error)
        {
            if (error is NotFound or NoSuchDevice or AccessDenied)
                return null;

            throw new Win32Exception(error);
        }
    }
}
