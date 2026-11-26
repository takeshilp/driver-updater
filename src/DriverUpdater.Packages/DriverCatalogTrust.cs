using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace DriverUpdater.Packages;

internal sealed class DriverCatalogTrust : IDisposable
{
    private static readonly Guid DriverPolicy = new("f750e6c3-38ee-11d1-85e5-00c04fc295ee");
    private readonly nint _admin;

    internal DriverCatalogTrust()
    {
        var policy = DriverPolicy;
        if (!CryptCATAdminAcquireContext2(out _admin, in policy, "SHA256", 0, 0))
            throw new Win32Exception(Marshal.GetLastPInvokeError());
    }

    internal static int VerifyInf(string inf, string expectedCatalog)
    {
        var signer = new InfSigner
        {
            Size = (uint)Marshal.SizeOf<InfSigner>(),
            CatalogFile = "",
            Signer = "",
            SignerVersion = ""
        };
        if (!SetupVerifyInfFileW(inf, 0, ref signer))
            return Marshal.GetLastPInvokeError();

        // The membership check independently pins the actual catalog bytes and exact local path.
        return string.Equals(Path.GetFileName(signer.CatalogFile), Path.GetFileName(expectedCatalog),
            StringComparison.OrdinalIgnoreCase) ? 0 : unchecked((int)0x800B0100);
    }

    internal int VerifyMember(string catalogPath, string memberPath)
    {
        using var member = File.OpenRead(memberPath);
        var handle = member.SafeFileHandle;
        uint length = 0;
        _ = CryptCATAdminCalcHashFromFileHandle2(_admin, handle, ref length, null, 0);
        if (length != 32)
            return LastError();

        byte[] hash = new byte[length];
        if (!CryptCATAdminCalcHashFromFileHandle2(_admin, handle, ref length, hash, 0))
            return LastError();

        var catalogInfo = new CatalogInfo
        {
            Size = (uint)Marshal.SizeOf<CatalogInfo>(),
            Path = catalogPath,
            MemberTag = Convert.ToHexString(hash),
            MemberPath = memberPath,
            MemberFile = handle.DangerousGetHandle(),
            CatAdmin = _admin
        };
        nint pointer = Marshal.AllocHGlobal(Marshal.SizeOf<CatalogInfo>());
        try
        {
            Marshal.StructureToPtr(catalogInfo, pointer, false);
            try
            {
                const uint uiNone = 2;
                const uint catalogChoice = 2;
                const uint verify = 1;
                const uint close = 2;
                const uint revocationExcludeRoot = 0x80;
                const uint disableWeakMd2Md4 = 0x2000;
                var trust = new TrustData
                {
                    Size = (uint)Marshal.SizeOf<TrustData>(),
                    UiChoice = uiNone,
                    UnionChoice = catalogChoice,
                    Data = pointer,
                    StateAction = verify,
                    ProviderFlags = revocationExcludeRoot | disableWeakMd2Md4
                };
                Guid action = DriverPolicy;
                int result = WinVerifyTrust(new nint(-1), in action, ref trust);
                trust.StateAction = close;
                _ = WinVerifyTrust(new nint(-1), in action, ref trust);
                GC.KeepAlive(member);
                return result;
            }
            finally
            {
                Marshal.DestroyStructure<CatalogInfo>(pointer);
            }
        }
        finally
        {
            Marshal.FreeHGlobal(pointer);
        }
    }

    private static int LastError()
    {
        int error = Marshal.GetLastPInvokeError();
        return error == 0 ? unchecked((int)0x800B0100) : error;
    }

    public void Dispose() => CryptCATAdminReleaseContext(_admin, 0);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct InfSigner
    {
        internal uint Size;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] internal string CatalogFile;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] internal string Signer;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] internal string SignerVersion;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct CatalogInfo
    {
        internal uint Size;
        internal uint CatalogVersion;
        [MarshalAs(UnmanagedType.LPWStr)] internal string Path;
        [MarshalAs(UnmanagedType.LPWStr)] internal string MemberTag;
        [MarshalAs(UnmanagedType.LPWStr)] internal string MemberPath;
        internal nint MemberFile;
        internal nint CalculatedHash;
        internal uint CalculatedHashLength;
        internal nint CatalogContext;
        internal nint CatAdmin;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TrustData
    {
        internal uint Size;
        internal nint PolicyCallback;
        internal nint SipClient;
        internal uint UiChoice;
        internal uint RevocationChecks;
        internal uint UnionChoice;
        internal nint Data;
        internal uint StateAction;
        internal nint State;
        internal nint UrlReference;
        internal uint ProviderFlags;
        internal uint UiContext;
        internal nint SignatureSettings;
    }

    [DllImport("setupapi.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupVerifyInfFileW(string infPath, nint alternatePlatform, ref InfSigner signer);

    [DllImport("wintrust.dll", ExactSpelling = true, CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptCATAdminAcquireContext2(
        out nint admin, in Guid subsystem, string hashAlgorithm, nint strongHashPolicy, uint flags);

    [DllImport("wintrust.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptCATAdminCalcHashFromFileHandle2(
        nint admin, SafeFileHandle file, ref uint hashLength, [Out] byte[]? hash, uint flags);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptCATAdminReleaseContext(nint admin, uint flags);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern int WinVerifyTrust(nint window, in Guid action, ref TrustData data);
}
