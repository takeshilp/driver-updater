using System.Runtime.InteropServices;
using System.Text;
using static DriverUpdater.Inventory.SetupApi;

namespace DriverUpdater.Updates;

internal static class InfApi
{
    internal const int MaxPath = 260;
    internal const uint EnumSingleInf = 0x00010000;
    internal const uint QuietInstall = 0x00800000;
    internal const uint CompatibleDriver = 2;
    internal const int NoCompatibleDrivers = unchecked((int)0xE0000228);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    internal struct DeviceInstallParameters
    {
        internal uint Size;
        internal uint Flags;
        internal uint ExtendedFlags;
        internal nint ParentWindow;
        internal nint MessageHandler;
        internal nint MessageHandlerContext;
        internal nint FileQueue;
        internal nuint ClassInstallReserved;
        internal uint Reserved;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = MaxPath)]
        internal string DriverPath;

        internal static DeviceInstallParameters Create() => new()
        {
            Size = (uint)Marshal.SizeOf<DeviceInstallParameters>(),
            DriverPath = string.Empty
        };
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    internal struct DriverInfo
    {
        internal uint Size;
        internal uint DriverType;
        internal nuint Reserved;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        internal string Description;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        internal string Manufacturer;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        internal string Provider;

        internal uint DateLow;
        internal uint DateHigh;
        internal ulong Version;

        internal static DriverInfo Create() => new()
        {
            Size = (uint)Marshal.SizeOf<DriverInfo>(),
            Description = string.Empty,
            Manufacturer = string.Empty,
            Provider = string.Empty
        };
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    internal struct DriverDetail
    {
        private uint size;
        private uint dateLow;
        private uint dateHigh;
        private uint compatibleOffset;
        private uint compatibleLength;
        private nuint reserved;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        private string sectionName;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = MaxPath)]
        private string infFileName;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        private string driverDescription;

        private char hardwareIds;

        internal static readonly uint Size = (uint)Marshal.SizeOf<DriverDetail>();
        internal static readonly int CompatibleOffset = Marshal.OffsetOf<DriverDetail>(nameof(compatibleOffset)).ToInt32();
        internal static readonly int CompatibleLength = Marshal.OffsetOf<DriverDetail>(nameof(compatibleLength)).ToInt32();
        internal static readonly int IdOffset = Marshal.OffsetOf<DriverDetail>(nameof(hardwareIds)).ToInt32();
    }

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    internal static extern DeviceSet SetupDiCreateDeviceInfoList(nint classGuid, nint parentWindow);

    [DllImport("setupapi.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiGetINFClassW(
        string file, out Guid classGuid, StringBuilder className, uint capacity, out uint requiredSize);

    [DllImport("setupapi.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiOpenDeviceInfoW(
        DeviceSet set, string instanceId, nint parentWindow, uint flags, ref DeviceInfo info);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiGetDeviceInstallParamsW(
        DeviceSet set, in DeviceInfo info, ref DeviceInstallParameters parameters);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiSetDeviceInstallParamsW(
        DeviceSet set, in DeviceInfo info, in DeviceInstallParameters parameters);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiBuildDriverInfoList(DeviceSet set, in DeviceInfo info, uint driverType);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiEnumDriverInfoW(
        DeviceSet set, in DeviceInfo info, uint driverType, uint index, ref DriverInfo driver);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiGetDriverInfoDetailW(
        DeviceSet set, in DeviceInfo info, in DriverInfo driver, nint buffer, uint bufferSize, out uint requiredSize);

    [DllImport("setupapi.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiDestroyDriverInfoList(DeviceSet set, in DeviceInfo info, uint driverType);
}
