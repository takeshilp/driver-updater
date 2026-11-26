using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace DriverUpdater.Inventory;

internal static class SetupApi
{
    internal const uint AllClasses = 0x4;
    internal const uint Present = 0x2;
    internal const int NoMoreItems = 259;
    internal const int InsufficientBuffer = 122;
    internal const int NotFound = 1168;
    internal const int AccessDenied = 5;
    internal const int NoSuchDevice = unchecked((int)0xE000020B);

    [StructLayout(LayoutKind.Sequential)]
    internal struct DeviceInfo
    {
        internal uint Size;
        internal Guid ClassGuid;
        internal uint DevInst;
        internal nuint Reserved;

        internal static DeviceInfo Create() => new() { Size = (uint)Marshal.SizeOf<DeviceInfo>() };
    }

    [StructLayout(LayoutKind.Sequential)]
    internal readonly struct PropertyKey(Guid category, uint id)
    {
        private readonly Guid category = category;
        private readonly uint id = id;
    }

    internal sealed class DeviceSet : SafeHandleMinusOneIsInvalid
    {
        public DeviceSet() : base(ownsHandle: true) { }

        protected override bool ReleaseHandle() => SetupDiDestroyDeviceInfoList(handle);
    }

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    internal static extern DeviceSet SetupDiGetClassDevsW(
        nint classGuid, nint enumerator, nint parentWindow, uint flags);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiEnumDeviceInfo(
        DeviceSet set, uint index, ref DeviceInfo info);

    [DllImport("setupapi.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiGetDeviceInstanceIdW(
        DeviceSet set, in DeviceInfo info, StringBuilder instanceId, uint capacity, out uint requiredSize);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool SetupDiGetDevicePropertyW(
        DeviceSet set, in DeviceInfo info, in PropertyKey key, out uint propertyType,
        [Out] byte[]? buffer, uint bufferSize, out uint requiredSize, uint flags);

    [DllImport("setupapi.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupDiDestroyDeviceInfoList(nint set);

    [DllImport("cfgmgr32.dll", ExactSpelling = true)]
    internal static extern uint CM_Get_DevNode_Status(out uint status, out uint problem, uint devInst, uint flags);
}
