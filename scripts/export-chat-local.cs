// Private to export-chat.ps1. Read only the existing archive and its local
// source index. Neither the client database nor a key provider is opened.
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace WechatExport
{
    public static class LocalFiles
    {
        // Windows ships SQLite. Restrict native DLL lookup to System32.
        const string Sqlite = "winsqlite3.dll";
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern int sqlite3_open_v2(byte[] path, out IntPtr db, int flags, IntPtr vfs);
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern int sqlite3_prepare_v2(IntPtr db, byte[] sql, int length, out IntPtr stmt, IntPtr tail);
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern int sqlite3_bind_text(IntPtr stmt, int index, byte[] text, int length, IntPtr destructor);
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern int sqlite3_step(IntPtr stmt);
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern IntPtr sqlite3_column_text(IntPtr stmt, int column);
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern int sqlite3_finalize(IntPtr stmt);
        [DllImport(Sqlite)] [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern int sqlite3_close(IntPtr db);

        static void Check(int result)
        {
            if (result != 0) throw new IOException("无法只读核对归档来源。");
        }

        static byte[] Utf8(string text) => Encoding.UTF8.GetBytes(text + '\0');

        static string[] Read(string path, string sql, params string[] args)
        {
            IntPtr db = IntPtr.Zero, stmt = IntPtr.Zero;
            try
            {
                Check(sqlite3_open_v2(Utf8(path), out db, 1 /* SQLITE_OPEN_READONLY */, IntPtr.Zero));
                Check(sqlite3_prepare_v2(db, Utf8(sql), -1, out stmt, IntPtr.Zero));
                for (int i = 0; i < args.Length; i++)
                {
                    byte[] value = Utf8(args[i]);
                    Check(sqlite3_bind_text(stmt, i + 1, value, value.Length - 1, new IntPtr(-1)));
                }
                var results = new List<string>();
                int step;
                while ((step = sqlite3_step(stmt)) == 100)
                    results.Add(Marshal.PtrToStringUTF8(sqlite3_column_text(stmt, 0)));
                if (step != 101) Check(step);
                return results.ToArray();
            }
            finally
            {
                if (stmt != IntPtr.Zero) sqlite3_finalize(stmt);
                if (db != IntPtr.Zero) sqlite3_close(db);
            }
        }

        public static string[] Context(string archive, string account, string chat) =>
            Read(archive, @"SELECT json FROM conversations WHERE account=?1 AND id=?2
                            UNION ALL SELECT value FROM state WHERE key='source_config'", account, chat);

        // The binding is the reader's SHA256(account + NUL + db_storage_root).
        // A stale observation or an alias from a different chat is insufficient.
        public static string[] Records(string index, string binding, string verbatim,
                                       string chat, string message) =>
            Read(index, @"SELECT CASE WHEN a.mid=r.mid THEN r.json END
                          FROM records r LEFT JOIN aliases a ON a.alias=r.alias
                          WHERE r.talker=?3 AND r.mid=?4
                            AND (SELECT count(*) FROM binding)=1
                            AND (SELECT id FROM binding) IN (?1,?2)",
                 binding, verbatim, chat, message);

        // A bounded import intentionally rolls the full source index back.
        // Verify the exact archived byte stream against the selected source
        // record. A live record or a conflicting alias always takes priority.
        public static string[] RangeRecord(string archive, string index, string binding, string verbatim,
                                            string account, string chat, string message)
        {
            if (Read(index, "SELECT name FROM sqlite_master WHERE type='table' AND name='range_proofs'").Length != 1)
                return Array.Empty<string>();
            var raw = Read(archive, "SELECT json FROM messages WHERE account=?1 AND conversation=?2 AND id=?3",
                           account, chat, message);
            if (raw.Length != 1 || String.IsNullOrEmpty(raw[0])) return Array.Empty<string>();
            string digest = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(Encoding.UTF8.GetBytes(raw[0]))).ToLowerInvariant();
            var proof = Read(index, @"SELECT p.digest FROM range_proofs p
                                      JOIN aliases a ON a.alias=p.alias AND a.mid=p.mid
                                      WHERE p.talker=?3 AND p.mid=?4 AND p.digest=?5
                                        AND (SELECT count(*) FROM binding)=1
                                        AND (SELECT id FROM binding) IN (?1,?2)
                                        AND NOT EXISTS (SELECT 1 FROM records r WHERE r.talker=?3 AND r.mid=?4)
                                        AND NOT EXISTS (SELECT 1 FROM records r WHERE r.alias=p.alias)",
                             binding, verbatim, chat, message, digest);
            return proof.Length == 1 ? raw : Array.Empty<string>();
        }

        public static bool HasWordStream(Stream file)
        {
            // A format check, not a Word renderer. No OLE object is activated.
            byte[] name = Encoding.Unicode.GetBytes("WordDocument\0");
            byte[] block = new byte[65536];
            if (file.Length < 1024 || file.Length % 512 != 0) return false;
            file.Position = 512;
            while (file.Position < file.Length)
            {
                int length = (int)Math.Min(block.Length, file.Length - file.Position);
                file.ReadExactly(block, 0, length);
                for (int i = 0; i + 128 <= length; i += 128)
                {
                    if (block[i + 66] == 2 && BitConverter.ToUInt16(block, i + 64) == name.Length &&
                        block.AsSpan(i, name.Length).SequenceEqual(name)) return true;
                }
            }
            return false;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        static extern uint GetFinalPathNameByHandleW(SafeFileHandle handle, StringBuilder path,
                                                      uint length, uint flags);
        [DllImport("kernel32.dll")]
        static extern bool GetFileInformationByHandle(SafeFileHandle handle, out FileInfoData info);
        [StructLayout(LayoutKind.Sequential)]
        struct FileInfoData
        {
            public uint attributes, createdLow, createdHigh, accessedLow, accessedHigh,
                        modifiedLow, modifiedHigh, serial, sizeHigh, sizeLow, links, indexHigh, indexLow;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct TagInfo { public uint attributes, tag; }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        static extern SafeFileHandle CreateFileW(string path, uint access, uint share, IntPtr security,
                                                 uint disposition, uint flags, IntPtr template);
        [DllImport("kernel32.dll")]
        static extern bool GetFileInformationByHandleEx(SafeFileHandle file, int kind, out TagInfo info, uint size);
        [DllImport("cldapi.dll", ExactSpelling = true)]
        [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
        static extern uint CfGetPlaceholderStateFromAttributeTag(uint attributes, uint tag);

        // Cloud Files marks a registered sync root as a reparse point. A
        // directory junction, symlink or merely named "OneDrive" is not one.
        // This exception only applies to ancestors of the verified source,
        // never to output paths or individual children/file placeholders.
        const uint NotLocal = 0x1000 | 0x40000 | 0x400000; // OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
        public static bool LocalRootFlags(uint attrs, uint tag, uint state) =>
            (attrs & (0x10 | 0x400 | NotLocal)) == (0x10 | 0x400) &&
            (tag & ~0x0000F000u) == 0x9000001Au && // IO_REPARSE_TAG_CLOUD family only
            (state & (0x01 | 0x02 | 0x10 | 0x20)) == 0x03; // placeholder + sync root, no partial state

        public static bool IsLocalSyncRoot(string path)
        {
            try
            {
                // Inspect the directory itself, without following a reparse point.
                using var handle = CreateFileW(path, 0x80, 7, IntPtr.Zero, 3,
                    0x02000000 | 0x00200000 | 0x00100000, IntPtr.Zero);
                if (handle.IsInvalid || !GetFileInformationByHandleEx(handle, 9, out var info, 8))
                    return false;
                if (!LocalRootFlags(info.attributes, info.tag,
                    CfGetPlaceholderStateFromAttributeTag(info.attributes, info.tag)))
                    return false;
                var actual = new StringBuilder(32768);
                uint n = GetFinalPathNameByHandleW(handle, actual, (uint)actual.Capacity, 0);
                return n != 0 && n < actual.Capacity &&
                    String.Equals(actual.ToString(), @"\\?\" + path, StringComparison.OrdinalIgnoreCase);
            }
            catch (DllNotFoundException) { return false; }
            catch (EntryPointNotFoundException) { return false; }
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        static extern IntPtr FindFirstFileNameW(string path, uint flags, ref uint length, StringBuilder link);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        static extern bool FindNextFileNameW(IntPtr search, ref uint length, StringBuilder link);
        [DllImport("kernel32.dll")]
        static extern bool FindClose(IntPtr search);

        // WeChat can retain one file under several months and append (1),
        // (2), ... on a repeated download. Only inspect these aliases as
        // metadata. Never select a file by removing its suffix.
        static bool WeChatCopyName(string original, string candidate)
        {
            if (String.Equals(original, candidate, StringComparison.Ordinal)) return true;
            string ext = Path.GetExtension(original);
            string stem = Path.GetFileNameWithoutExtension(original);
            if (ext.Length < 2 || stem.Length == 0 ||
                !candidate.StartsWith(stem + "(", StringComparison.Ordinal) ||
                !candidate.EndsWith(")" + ext, StringComparison.Ordinal)) return false;
            int n = candidate.Length - stem.Length - ext.Length - 2;
            if (n < 1 || n > 5 || candidate[stem.Length + 1] == '0') return false;
            for (int i = 1; i <= n; ++i)
                if (candidate[stem.Length + i] < '0' || candidate[stem.Length + i] > '9') return false;
            return true;
        }

        // Only admit a file selected by its original date, name, size and
        // checksum. WeChat may also link the same bytes into a merged
        // history card in this exact conversation. All link names must be
        // accounted for. No alias is followed or used as a candidate path.
        static bool MonthlyCopies(string path, uint count, string chatHash)
        {
            if (count < 2 || count > 64 || path.Length < 4 || path[1] != ':') return false;
            string monthDir = Path.GetDirectoryName(path);
            string root = Path.GetDirectoryName(monthDir);
            if (!root.EndsWith(@"\msg\file", StringComparison.OrdinalIgnoreCase)) return false;
            string prefix = root.Substring(2) + @"\";
            if (String.IsNullOrEmpty(chatHash) ||
                !System.Text.RegularExpressions.Regex.IsMatch(chatHash, @"\A[a-f0-9]{32}\z")) return false;
            string recordPrefix = Path.GetDirectoryName(root).Substring(2) + @"\attach\" + chatHash + @"\";
            string name = Path.GetFileName(path);
            var link = new StringBuilder(32768);
            uint n = (uint)link.Capacity;
            IntPtr search = FindFirstFileNameW(path, 0, ref n, link);
            if (search == new IntPtr(-1)) return false;
            try
            {
                var names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                do
                {
                    string relative = link.ToString();
                    if (!names.Add(relative) || names.Count > count) return false;
                    bool monthly = relative.StartsWith(prefix, StringComparison.OrdinalIgnoreCase);
                    if (!monthly && !relative.StartsWith(recordPrefix, StringComparison.OrdinalIgnoreCase)) return false;
                    string[] parts = relative.Substring(monthly ? prefix.Length : recordPrefix.Length).Split('\\');
                    if (monthly) {
                        if (parts.Length != 2 || !WeChatCopyName(name, parts[1])) return false;
                    } else {
                        if (parts.Length != 6 || parts[1] != "Rec" || parts[3] != "F" ||
                            !String.Equals(parts[5], name, StringComparison.Ordinal) ||
                            !System.Text.RegularExpressions.Regex.IsMatch(parts[2], @"\A[0-9a-f]{16}\z") ||
                            !System.Text.RegularExpressions.Regex.IsMatch(parts[4], @"\A[0-9]{1,6}(?:_[0-9]{1,6}){0,11}\z"))
                            return false;
                    }
                    if (!DateTime.TryParseExact(parts[0], "yyyy-MM",
                            System.Globalization.CultureInfo.InvariantCulture,
                            System.Globalization.DateTimeStyles.None, out _)) return false;
                    n = (uint)link.Capacity;
                    link.Clear();
                } while (FindNextFileNameW(search, ref n, link));
                return Marshal.GetLastWin32Error() == 38 /* ERROR_HANDLE_EOF */
                    && names.Count == count && names.Contains(path.Substring(2));
            }
            finally { FindClose(search); }
        }

        public static FileStream Open(string path) => OpenLocal(path, null);
        public static FileStream OpenMonthly(string path, string chatHash) => OpenLocal(path, chatHash);

        static FileStream OpenLocal(string path, string chatHash)
        {
            // Recheck the open handle before reading. Hold it through hashing
            // and copying so a path replacement cannot swap in another file.
            // Refuse cloud-only content before opening a data stream. Keep
            // OPEN_NO_RECALL and re-check the actual file handle as well.
            const uint blocked = NotLocal | 0x400 | 0x10;
            if (((uint)File.GetAttributes(path) & blocked) != 0)
                throw new InvalidDataException("附件不在本机或路径不可核对");
            var handle = CreateFileW(path, 0x80000000, 1, IntPtr.Zero, 3, 0x00200000 | 0x00100000, IntPtr.Zero);
            if (handle.IsInvalid) { handle.Dispose(); throw new IOException("附件不可读取"); }
            FileStream file;
            try { file = new FileStream(handle, FileAccess.Read); }
            catch { handle.Dispose(); throw; }
            try
            {
                var actual = new StringBuilder(32768);
                uint length = GetFinalPathNameByHandleW(file.SafeFileHandle, actual, (uint)actual.Capacity, 0);
                if (length == 0 || length >= actual.Capacity ||
                    !String.Equals(actual.ToString(), @"\\?\" + path, StringComparison.OrdinalIgnoreCase) ||
                    !GetFileInformationByHandle(file.SafeFileHandle, out var info) ||
                    (info.attributes & blocked) != 0 ||
                    (info.links != 1 && (!MonthlyCopies(path, info.links, chatHash) ||
                        !GetFileInformationByHandle(file.SafeFileHandle, out var after) || info.links != after.links)))
                    throw new InvalidDataException("附件实际位置或链接关系无法确认");
                return file;
            }
            catch { file.Dispose(); throw; }
        }
    }
}
