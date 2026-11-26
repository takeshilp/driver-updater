using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace DriverUpdater.Packages;

internal sealed class WindowsInf : SafeHandleMinusOneIsInvalid
{
    private const int BufferLimit = 65_536;

    public WindowsInf() : base(ownsHandle: true) { }

    internal static WindowsInf Open(string path)
    {
        const uint win4InfStyle = 2;
        var inf = SetupOpenInfFileW(path, null, win4InfStyle, out _);
        if (!inf.IsInvalid)
            return inf;

        int error = Marshal.GetLastPInvokeError();
        inf.Dispose();
        throw new Win32Exception(error);
    }

    protected override bool ReleaseHandle()
    {
        SetupCloseInfFile(handle);
        return true;
    }

    internal string? GetCatalog()
    {
        const uint infHandleInput = 1;
        _ = SetupGetInfInformationW(this, infHandleInput, null, 0, out uint size);
        if (size == 0 || size > BufferLimit)
            throw new InvalidDataException("Could not read INF version information.");

        byte[] information = new byte[size];
        if (!SetupGetInfInformationW(this, infHandleInput, information, size, out _))
            throw new Win32Exception(Marshal.GetLastPInvokeError());

        var original = new OriginalFileInfo
        {
            Size = (uint)Marshal.SizeOf<OriginalFileInfo>(),
            Filename = "",
            Catalog = ""
        };
        if (!SetupQueryInfOriginalFileInformationW(information, 0, 0, ref original))
            throw new Win32Exception(Marshal.GetLastPInvokeError());

        return string.IsNullOrWhiteSpace(original.Catalog) ? null : original.Catalog;
    }

    internal IEnumerable<string> Sections()
    {
        var name = new StringBuilder(256);
        for (uint index = 0; index < 8192; index++)
        {
            if (!SetupEnumInfSectionsW(this, index, name, (uint)name.Capacity, out _))
            {
                var error = Marshal.GetLastPInvokeError();
                if (error == 259)
                    yield break;

                throw new Win32Exception(error);
            }

            yield return name.ToString();
        }

        throw new InvalidDataException("The INF contains too many sections.");
    }

    internal IEnumerable<Context> Lines(string section, string? key = null)
    {
        if (!SetupFindFirstLineW(this, section, key, out var context))
            yield break;

        do
        {
            yield return context;
        }
        while (key is null
            ? SetupFindNextLine(in context, out context)
            : SetupFindNextMatchLineW(in context, key, out context));
    }

    internal static uint FieldCount(Context context) => SetupGetFieldCount(in context);

    internal static string? Field(Context context, uint index)
    {
        _ = SetupGetStringFieldW(in context, index, null, 0, out uint size);
        if (size is 0 or > 4096)
            return null;

        var result = new StringBuilder((int)size);
        return SetupGetStringFieldW(in context, index, result, size, out _) ? result.ToString() : null;
    }

    internal string? Value(string section, string key) =>
        SetupFindFirstLineW(this, section, key, out var context) ? Field(context, 1) : null;

    [StructLayout(LayoutKind.Sequential)]
    internal struct Context
    {
        private nint inf;
        private nint currentInf;
        private uint section;
        private uint line;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct OriginalFileInfo
    {
        internal uint Size;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] internal string Filename;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] internal string Catalog;
    }

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern WindowsInf SetupOpenInfFileW(string fileName, string? infClass, uint style, out uint errorLine);

    [DllImport("setupapi.dll", ExactSpelling = true)]
    private static extern void SetupCloseInfFile(nint inf);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupGetInfInformationW(
        WindowsInf inf, uint searchControl, [Out] byte[]? output, uint size, out uint required);

    [DllImport("setupapi.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupQueryInfOriginalFileInformationW(
        byte[] infInformation, uint index, nint platform, ref OriginalFileInfo originalInfo);

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupEnumInfSectionsW(
        WindowsInf inf, uint index, StringBuilder name, uint size, out uint required);

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupFindFirstLineW(WindowsInf inf, string section, string? key, out Context context);

    [DllImport("setupapi.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupFindNextLine(in Context context, out Context nextContext);

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupFindNextMatchLineW(in Context context, string key, out Context nextContext);

    [DllImport("setupapi.dll", ExactSpelling = true)]
    private static extern uint SetupGetFieldCount(in Context context);

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupGetStringFieldW(
        in Context context, uint fieldIndex, StringBuilder? buffer, uint size, out uint required);
}
