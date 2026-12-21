using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;
using System.Windows.Automation;

namespace SidebarOrigin
{
    sealed class Stop : Exception
    {
        public readonly string Status;
        public Stop(string s, string d) : base(d)
        {
            Status = s;
        }
    }

    sealed class Answer
    {
        public string status;
        public string detail;
        public Answer(string s, string d)
        {
            status = s;
            detail = d;
        }
    }

    sealed class Origin
    {
        public string Account, Chat, ChatName, Sender, Text, Kind, Id;
        public long Timestamp;
        public int NameCount, MatchCount, SecondCount;
        public bool Complete;
    }

    // Fact is also used by offline checks. No AutomationElement is created in Offline().
    sealed class Fact
    {
        public AutomationElement Element;
        public string Key, Name, Class, Id, Framework;
        public int Type, Parent;
        public bool Visible, NativeBranch;
        public string[] Parts;
        public DateTime? Date;
        public TimeSpan? Time;
    }

    static class Native
    {
        internal delegate bool EnumProc(IntPtr h, IntPtr p);
        [DllImport("user32.dll")]
        internal static extern bool EnumWindows(EnumProc f, IntPtr p);
        [DllImport("user32.dll")]
        internal static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
        [DllImport("user32.dll")]
        internal static extern bool IsWindow(IntPtr h);
        [DllImport("user32.dll")]
        internal static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll")]
        internal static extern IntPtr GetAncestor(IntPtr h, uint flags);
        [DllImport("kernel32.dll", SetLastError = true)]
        internal static extern IntPtr OpenProcess(uint rights, bool inherit, uint pid);
        [DllImport("kernel32.dll")]
        internal static extern bool CloseHandle(IntPtr h);
        [DllImport("kernel32.dll")]
        internal static extern uint WaitForSingleObject(IntPtr h, uint ms);
        [DllImport("kernel32.dll", SetLastError = true)]
        internal static extern bool GetProcessTimes(IntPtr h, out long created, out long ended, out long kernel, out long user);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern bool QueryFullProcessImageName(IntPtr h, uint flags, StringBuilder path, ref uint size);
    }

    public static class Runner
    {
        static JavaScriptSerializer Json()
        {
            return new JavaScriptSerializer
            {
                MaxJsonLength = 1048576,
                RecursionLimit = 32
            };
        }

        static Dictionary<string, object> Map(object x)
        {
            return x as Dictionary<string, object>;
        }

        static object Get(Dictionary<string, object> m, string k)
        {
            object v;
            return m != null && m.TryGetValue(k, out v) ? v : null;
        }

        static string Str(Dictionary<string, object> m, string k)
        {
            return Get(m, k) as string ?? "";
        }

        static long Num(Dictionary<string, object> m, string k)
        {
            long n;
            return Int64.TryParse(Convert.ToString(Get(m, k), CultureInfo.InvariantCulture), NumberStyles.Integer, CultureInfo.InvariantCulture, out n) ? n : 0;
        }

        static bool Yes(Dictionary<string, object> m, string k)
        {
            return Object.Equals(Get(m, k), true);
        }

        static string Norm(string s)
        {
            return Regex.Replace((s ?? "").Replace('\u00a0', ' '), @"\s+", " ").Trim();
        }

        static bool Eq(string a, string b)
        {
            return String.Equals(Norm(a), Norm(b), StringComparison.Ordinal);
        }

        static bool Aid(string id, string segment)
        {
            return (id ?? "").Split('.').Any(x => x == segment);
        }

        static Origin ParseOrigin(Dictionary<string, object> s)
        {
            if (s == null)
                throw new Stop("invalid_request", "缺少已核实的归档来源。");
            var o = new Origin
            {
                Account = Str(s, "account_id"),
                Chat = Str(s, "conversation_id"),
                ChatName = Str(s, "conversation_name"),
                Sender = Str(s, "sender_name"),
                Text = Str(s, "text"),
                Kind = Str(s, "message_kind"),
                Id = Str(s, "message_id"),
                Timestamp = Num(s, "timestamp_ms"),
                NameCount = (int)Num(s, "conversation_name_match_count"),
                MatchCount = (int)Num(s, "archive_match_count"),
                SecondCount = (int)Num(s, "archive_second_count"),
                Complete = Yes(s, "archive_match_count_complete")
            };
            if (new[]
            {
                o.Account,
                o.Chat,
                o.ChatName,
                o.Id,
                o.Text
            }.Any(String.IsNullOrWhiteSpace) || o.Timestamp <= 0 || o.Text.Length > 131072 || o.ChatName.Length > 1024 || o.Sender.Length > 1024)
                throw new Stop("invalid_request", "来源身份、外层时间或可读正文不完整，无法原生定位。");
            if (o.Kind != "text" && o.Kind != "quote" && o.Kind != "forward")
                throw new Stop("unsupported_source", "该来源类型尚无可核实的原生消息定位方式。");
            return o;
        }

        static DateTime Sent(Origin o)
        {
            return new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc).AddMilliseconds(o.Timestamp).ToLocalTime();
        }

        static bool IsTimeLabel(string s, out DateTime? date, out TimeSpan? time)
        {
            date = null;
            time = null;
            s = (s ?? "").Trim();
            Match m;
            m = Regex.Match(s, @"^(?<y>20\d{2})[年/.-](?<m>\d{1,2})[月/.-](?<d>\d{1,2})日?(?:\s+(?<h>\d{1,2}):(?<n>\d{2})(?::\d{2})?)?$");
            if (m.Success)
            {
                try
                {
                    date = new DateTime(Int32.Parse(m.Groups["y"].Value), Int32.Parse(m.Groups["m"].Value), Int32.Parse(m.Groups["d"].Value));
                    if (m.Groups["h"].Success)
                        time = new TimeSpan(Int32.Parse(m.Groups["h"].Value), Int32.Parse(m.Groups["n"].Value), 0);
                    return true;
                }
                catch
                {
                    return false;
                }
            }

            m = Regex.Match(s, @"^(?<day>今天|昨天|Today|Yesterday)?\s*(?<h>\d{1,2}):(?<n>\d{2})(?::\d{2})?$", RegexOptions.IgnoreCase);
            if (m.Success)
            {
                int h = Int32.Parse(m.Groups["h"].Value), n = Int32.Parse(m.Groups["n"].Value);
                if (h > 23 || n > 59)
                    return false;
                time = new TimeSpan(h, n, 0);
                string d = m.Groups["day"].Value;
                if (d.Length > 0)
                    date = DateTime.Now.Date.AddDays(d == "昨天" || d.Equals("Yesterday", StringComparison.OrdinalIgnoreCase) ? -1 : 0);
                return true;
            }

            if (s == "今天" || s == "Today")
            {
                date = DateTime.Now.Date;
                return true;
            }

            if (s == "昨天" || s == "Yesterday")
            {
                date = DateTime.Now.Date.AddDays(-1);
                return true;
            }

            return false;
        }

        // Only complete visible text qualifies. A matching excerpt or an ellipsis is not an identity.
        static bool Body(Fact f, Origin o)
        {
            if (f.Parts == null)
                return false;
            if (o.Kind == "forward")
                return f.Parts.Any(p => Eq(p, o.Text))
                    && f.Parts.Any(p => p == "聊天记录" || p == "合并转发" || p == "Chat History");
            var body = new List<string>();
            foreach (string p in f.Parts)
            {
                DateTime? d;
                TimeSpan? t;
                if (IsTimeLabel(p, out d, out t) || Eq(p, o.Sender))
                    continue;
                body.Add(p);
            }

            return body.Count > 0 && Eq(String.Join("\n", body), o.Text);
        }

        static bool Sender(Fact f, Origin o)
        {
            return !String.IsNullOrWhiteSpace(o.Sender) && f.Parts != null && f.Parts.Any(p => Eq(p, o.Sender));
        }

        static bool Clock(Fact f, Origin o, bool requireDate)
        {
            var dt = Sent(o);
            if (!f.Time.HasValue || f.Time.Value.Hours != dt.Hour || f.Time.Value.Minutes != dt.Minute
                || (requireDate && !f.Date.HasValue) || (f.Date.HasValue && f.Date.Value.Date != dt.Date))
                return false;
            // A second label in the same row cannot override a contradictory
            // timestamp (e.g. from a quoted or forwarded message).
            foreach (var part in f.Parts)
            {
                DateTime? date;
                TimeSpan? time;
                if (IsTimeLabel(part, out date, out time) &&
                    ((date.HasValue && date.Value.Date != dt.Date) ||
                    (time.HasValue && (time.Value.Hours != dt.Hour || time.Value.Minutes != dt.Minute))))
                    return false;
            }
            return true;
        }

        static List<Fact> Matches(List<Fact> facts, Origin o, bool requireDate)
        {
            return facts.Where(f => Body(f, o) && Sender(f, o) && Clock(f, o, requireDate)
                && CompatibleSecond(f, o)).ToList();
        }

        static bool CompatibleSecond(Fact f, Origin o)
        {
            if (!Distinguishable(o) || f.Parts == null)
                return false;
            var seconds = f.Parts.Where(p => {
                DateTime? date; TimeSpan? time;
                return IsTimeLabel(p, out date, out time) && time.HasValue
                    && Regex.IsMatch(p.Trim(), @"\d{1,2}:\d{2}:\d{2}$");
            }).Select(p => p.Trim().Substring(p.Trim().Length - 2)).Distinct().ToList();
            return seconds.Count == 0 ? UniqueArchive(o)
                : seconds.Count == 1 && seconds[0] == Sent(o).Second.ToString("00", CultureInfo.InvariantCulture);
        }

        static bool Distinguishable(Origin o)
        {
            return o.Complete && o.MatchCount >= 1 && o.SecondCount == 1;
        }

        static bool UniqueArchive(Origin o)
        {
            return Distinguishable(o) && o.MatchCount == 1;
        }

        // Validate the requested source before opening a session. A nearby
        // search anchor can never make two identical source rows distinguishable.
        static void CheckSource(Origin source, Dictionary<string, object> data)
        {
            if (Num(data, "schema_version") != 1 || !Yes(data, "archive_verified") || !Object.Equals(Get(data,"client_verified"), false) || String.IsNullOrWhiteSpace(source.Sender))
                throw new Stop("source_unverified", "归档身份或外层发送人不完整，未操作微信。");
            if (source.NameCount != 1)
                throw new Stop("conversation_unverified", "会话名称不能唯一对应所选会话，未按名称操作微信。");
            if (source.SecondCount != 1 || !Distinguishable(source))
                throw new Stop("message_ambiguous", "外层消息同秒重复或归档核对不完整，未用邻近消息代替定位。");
            string path = Str(data, "nested_path");
            bool inner = Yes(data, "has_inner_text");
            bool valid = source.Kind == "forward"
                ? inner && Regex.IsMatch(path, @"\A(?:/(?:0|[1-9][0-9]*)){1,8}\z")
                : inner ? source.Kind == "quote" && path == "quote" : path.Length == 0;
            if (!valid)
                throw new Stop("source_unverified", "无法核对所选条目与外层消息的关系，未操作微信。");
        }

        // UIA selection, focus and visibility never prove a native highlight.
        static Answer Observe(bool chatBound, bool history, List<Fact> rows, Origin source)
        {
            if (!chatBound)
                return history
                    ? new Answer("search_only", "仅发现聊天记录或搜索窗口，无法确认目标会话和气泡落点。")
                    : new Answer("conversation_unverified", "未读到与来源会话标识一致的聊天窗口。未按名称切换聊天。");
            var matches = Matches(rows, source, true);
            if (matches.Count > 1)
                return new Answer("landing_ambiguous", "同一会话有多条相符的候选消息，未选取首条。");
            if (matches.Count == 0)
                return new Answer("chat_only", "会话标识相符，未核实发送人、日期时间和完整消息。");
            return new Answer("highlight_unverified", source.Kind == "forward"
                ? "仅看到外层转发卡片候选，无法核实原气泡标识、高亮或卡片内的指定条目。"
                : "可见消息与归档相符，未读到微信气泡的稳定标识和高亮状态。");
        }

        sealed class Session : IDisposable
        {
            readonly Stopwatch clock = Stopwatch.StartNew();
            readonly IntPtr hwnd;
            readonly int pid;
            readonly long creation;
            readonly IntPtr process;
            readonly Origin source;
            string stage = "入口";
            const int Budget = 20000;
            public Session(Dictionary<string, object> r, Origin o)
            {
                source = o;
                long h = Num(r, "main_hwnd");
                pid = (int)Num(r, "main_pid");
                if (h <= 0 || pid <= 0)
                    throw new Stop("invalid_request", "需要当前侧栏所属微信窗口及进程。");
                hwnd = new IntPtr(h);
                process = Native.OpenProcess(0x101000, false, (uint)pid);
                if (process == IntPtr.Zero)
                    throw new Stop("target_unavailable", "无法用公开的有限查询权限核实侧栏所属微信进程。");
                try
                {
                    long ended, kernel, user;
                    if (!Native.GetProcessTimes(process, out creation, out ended, out kernel, out user))
                        throw new Stop("target_unavailable", "无法读取微信进程创建时间。");
                    Check();
                }
                catch
                {
                    Native.CloseHandle(process);
                    throw;
                }
            }

            public void Dispose()
            {
                Native.CloseHandle(process);
            }

            void Check()
            {
                uint p;
                if (clock.ElapsedMilliseconds > Budget)
                    throw new Stop("timeout", "原生定位达到时间上限；已停止，不会自动重投。");
                long created, ended, kernel, user;
                if (!Native.IsWindow(hwnd) || Native.GetAncestor(hwnd, 2) != hwnd || Native.GetWindowThreadProcessId(hwnd, out p) == 0 || p != pid || Native.WaitForSingleObject(process, 0) != 258 || !Native.GetProcessTimes(process, out created, out ended, out kernel, out user) || created != creation)
                    throw new Stop("target_changed", "微信窗口或进程实例已变化，已停止定位。");
                var path = new StringBuilder(32768);
                uint size = (uint)path.Capacity;
                if (!Native.QueryFullProcessImageName(process, 0, path, ref size))
                    throw new Stop("target_unavailable", "无法用有限查询权限核实微信可执行文件。");
                string exe = System.IO.Path.GetFileName(path.ToString());
                if (!exe.Equals("Weixin.exe", StringComparison.OrdinalIgnoreCase) && !exe.Equals("WeChat.exe", StringComparison.OrdinalIgnoreCase))
                    throw new Stop("target_changed", "侧栏所属窗口不再属于已核实的微信进程。");
            }

            AutomationElement Main()
            {
                Check();
                return AutomationElement.FromHandle(hwnd);
            }

            Fact Read(AutomationElement e, int parent)
            {
                Check();
                var c = e.Current;
                if (c.ProcessId != pid)
                    throw new Stop("target_changed", "控件所属进程发生变化。");
                bool secret = c.IsPassword || c.ControlType == ControlType.Edit || c.ControlType == ControlType.Document;
                var result = new Fact
                {
                    Element = e,
                    Key = String.Join(":", e.GetRuntimeId()),
                    Name = secret ? "" : c.Name ?? "",
                    Class = c.ClassName ?? "",
                    Id = c.AutomationId ?? "",
                    Framework = c.FrameworkId ?? "",
                    Type = c.ControlType.Id,
                    Parent = parent,
                    Visible = !c.IsOffscreen,
                };
                result.NativeBranch = !Web(result) && result.Framework == "Qt" && result.Class.StartsWith("mmui::", StringComparison.Ordinal);
                return result;
            }

            static bool Web(Fact f)
            {
                return f.Type == ControlType.Document.Id || f.Framework == "Chrome" || f.Framework == "Edge"
                    || f.Framework == "InternetExplorer" || f.Framework == "Mozilla"
                    || f.Class.StartsWith("Chrome", StringComparison.Ordinal)
                    || f.Class.IndexOf("WebView", StringComparison.OrdinalIgnoreCase) >= 0;
            }

            List<Fact> Scan(AutomationElement root)
            {
                var found = new List<Fact>();
                var q = new Queue<Tuple<AutomationElement, int, int>>();
                q.Enqueue(Tuple.Create(root, -1, 0));
                var seen = new HashSet<string>();
                while (q.Count > 0)
                {
                    Check();
                    if (found.Count >= 1000)
                        throw new Stop("inspection_incomplete", "本次公开控件树超过有界读取范围，无法证明唯一匹配。");
                    var item = q.Dequeue();
                    // Embedded pages may supply a different process. Their subtree
                    // cannot establish native chat, settings, or message identity.
                    if (item.Item1.Current.ProcessId != pid && item.Item2 >= 0)
                        continue;
                    var f = Read(item.Item1, item.Item2);
                    if (f.Parent >= 0 && found[f.Parent].NativeBranch && !Web(f) && f.Framework == "Qt")
                        f.NativeBranch = true;
                    if (!seen.Add(f.Key))
                        continue;
                    int index = found.Count;
                    found.Add(f);
                    if (f.Type == ControlType.Edit.Id || Web(f))
                        continue;
                    var walker = TreeWalker.RawViewWalker;
                    var child = walker.GetFirstChild(item.Item1);
                    if (item.Item3 >= 20 && child != null)
                        throw new Stop("inspection_incomplete", "控件树深度超限，未把未读取部分当成不存在。");
                    while (child != null)
                    {
                        if (q.Count + found.Count >= 1000)
                            throw new Stop("inspection_incomplete", "控件树候选超过有界读取范围。");
                        q.Enqueue(Tuple.Create(child, index, item.Item3 + 1));
                        child = walker.GetNextSibling(child);
                    }
                }

                return found;
            }

            List<Fact> Windows()
            {
                var list = new List<IntPtr>();
                Native.EnumProc cb = delegate (IntPtr h, IntPtr p)
                {
                    uint owner;
                    Native.GetWindowThreadProcessId(h, out owner);
                    if (owner == pid && Native.IsWindowVisible(h))
                        list.Add(h);
                    return true;
                };
                if (!Native.EnumWindows(cb, IntPtr.Zero))
                    throw new Stop("inspection_incomplete", "微信窗口枚举未完整结束。");
                GC.KeepAlive(cb);
                var facts = new List<Fact>();
                foreach (var h in list)
                {
                    var e = AutomationElement.FromHandle(h);
                    if (e != null && e.Current.ProcessId == pid)
                        facts.Add(Read(e, -1));
                }

                return facts;
            }

            static bool IsHistory(Fact f)
            {
                return f.Class == "mmui::SearchMsgWindow" || f.Class == "mmui::SearchMsgUniqueChatWindow" || Aid(f.Id, "GlobalSearchMsgWindow");
            }

            static bool IsMessageList(Fact f)
            {
                return f.Type == ControlType.List.Id && !Aid(f.Id, "chat_log_message_list")
                    && (Aid(f.Id, "chat_message_list") || f.Name == "消息" || f.Name == "Messages" || f.Name == "訊息");
            }

            static Fact One(IEnumerable<Fact> x, string status, string detail)
            {
                var a = x.ToList();
                if (a.Count != 1)
                    throw new Stop(status, detail);
                return a[0];
            }

            bool HasOwnAccount(List<Fact> tree)
            {
                for (int i = 0; i < tree.Count; i++)
                {
                    var f = tree[i];
                    if (!f.Visible || !f.NativeBranch || f.Type != ControlType.Text.Id || !(f.Name == "微信号：" + source.Account
                        || f.Name == "微信号: " + source.Account || f.Name == "WeChat ID: " + source.Account))
                        continue;
                    bool messageOrWeb = false, settings = false;
                    for (int p = f.Parent; p >= 0; p = tree[p].Parent)
                    {
                        if (tree[p].NativeBranch && tree[p].Class == "mmui::PreferenceWindow")
                            settings = true;
                        if (Web(tree[p]) || tree[p].Type == ControlType.ListItem.Id || Aid(tree[p].Id, "chat_message_list")
                            || Aid(tree[p].Id, "chat_log_message_list"))
                            messageOrWeb = true;
                    }
                    if (settings && !messageOrWeb)
                        return true;
                }
                return false;
            }

            List<Fact> Rows(List<Fact> tree)
            {
                var list = One(tree.Where(f => f.NativeBranch && IsMessageList(f)),
                    "results_unavailable", "无法读取唯一的原生聊天消息列表，未以搜索结果或会话列表代替。");
                var all = Scan(list.Element);
                var rows = new List<Fact>();
                DateTime? date = null;
                for (int i = 1; i < all.Count; i++)
                {
                    var f = all[i];
                    if (!f.NativeBranch || f.Type != ControlType.ListItem.Id || !f.Visible)
                        continue;
                    bool ancestorRow = false;
                    for (int n = f.Parent; n > 0; n = all[n].Parent)
                        if (all[n].Type == ControlType.ListItem.Id)
                        {
                            ancestorRow = true;
                            break;
                        }

                    if (ancestorRow)
                        continue;
                    var parts = new List<string>();
                    var inside = Scan(f.Element);
                    foreach (var p in inside.Where(x => x.Visible && x.NativeBranch && x.Type != ControlType.Button.Id && x.Type != ControlType.MenuItem.Id && x.Type != ControlType.Edit.Id && x.Type != ControlType.Document.Id))
                    {
                        if (!String.IsNullOrWhiteSpace(p.Name))
                            foreach (string s in p.Name.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries))
                                if (!parts.Contains(s.Trim()))
                                    parts.Add(s.Trim());
                    }

                    f.Parts = parts.ToArray();
                    DateTime? rowDate = null;
                    TimeSpan? rowTime = null;
                    foreach (string s in parts)
                    {
                        DateTime? d;
                        TimeSpan? t;
                        if (IsTimeLabel(s, out d, out t))
                        {
                            if (d.HasValue)
                                rowDate = d;
                            if (t.HasValue)
                                rowTime = t;
                        }
                    }

                    if (parts.Count == 1 && IsTimeLabel(parts[0], out rowDate, out rowTime))
                    {
                        if (rowDate.HasValue)
                            date = rowDate;
                        continue;
                    }

                    f.Date = rowDate ?? date;
                    // A time separator may cover several messages spanning minutes.
                    // Never copy that minute onto each following message.
                    f.Time = rowTime;
                    rows.Add(f);
                }

                return rows;
            }

            public Answer Run()
            {
                stage = "公开控件";
                var main = Read(Main(), -1);
                var windows = Windows();
                bool history = windows.Any(IsHistory);
                if (!main.NativeBranch && !windows.Any(f => f.NativeBranch && f.Class == "mmui::ChatSingleWindow"))
                {
                    if (history)
                        return Observe(false, true, null, source);
                    throw new Stop("uia_unavailable", "微信未向 Windows 提供可核实的消息行和定位动作。请按下方原话和时间查找。");
                }
                stage = "账号";
                // Check only already open, native settings. Never open settings
                // or use account-like text from messages for this check.
                var settings = windows.Where(f => f.NativeBranch && f.Class == "mmui::PreferenceWindow").ToList();
                if (settings.Count != 1 || !HasOwnAccount(Scan(settings[0].Element)))
                    throw new Stop("account_unverified", "未能从已公开的设置核实来源账号，未切换会话。");
                stage = "会话";
                var chat = windows.Where(f => f.NativeBranch && f.Class == "mmui::ChatSingleWindow"
                    && f.Id == "ChatSingleWindow" + source.Chat).ToList();
                if (chat.Count != 1)
                    return Observe(false, history, null, source);
                stage = "聊天气泡";
                var rows = Rows(Scan(chat[0].Element));
                Check();
                var current = Read(chat[0].Element, -1);
                if (current.Key != chat[0].Key || current.Id != chat[0].Id || !current.NativeBranch ||
                    !HasOwnAccount(Scan(settings[0].Element)))
                    throw new Stop("target_changed", "核对期间账号或会话发生变化，已停止检查。");
                Check();
                return Observe(true, history, rows, source);
            }

            public string Stage
            {
                get
                {
                    return stage;
                }
            }

        }

        static void Need(bool condition, string code)
        {
            if (!condition)
                throw new Exception(code);
        }

        static void ExpectRefusal(Origin source, Dictionary<string, object> data, string status)
        {
            try { CheckSource(source, data); }
            catch (Stop e) { Need(e.Status == status, "wrong_source_refusal"); return; }
            throw new Exception("unsafe_source_accepted");
        }

        static Answer Offline()
        {
            var o = new Origin
            {
                Sender = "合成发送者",
                Text = "合成正文",
                Timestamp = new DateTimeOffset(2026, 11, 30, 12, 34, 22, TimeZoneInfo.Local.GetUtcOffset(new DateTime(2026, 11, 30))).ToUnixTimeMilliseconds(),
                Complete = true,
                SecondCount = 1,
                MatchCount = 1
            };
            var f = new Fact
            {
                Parts = new[]
                {
                    "合成发送者",
                    "2026/11/30 12:34",
                    "合成正文"
                },
                Date = new DateTime(2026, 11, 30),
                Time = new TimeSpan(12, 34, 0)
            };
            Need(Matches(new List<Fact> { f }, o, true).Count == 1, "exact");
            Need(Matches(new List<Fact> { f, f }, o, true).Count == 2, "duplicate");
            f.Parts = new[] { o.Sender, "2026/11/29 12:34", "2026/11/30 12:34", o.Text };
            Need(Observe(true, false, new List<Fact> { f }, o).status == "chat_only", "contradictory_dates");
            f.Parts = new[] { o.Sender, "2026/11/30 12:34", o.Text };
            Need(Observe(false, true, new List<Fact> { f }, o).status == "search_only", "search_not_landing");
            Need(Observe(false, false, new List<Fact> { f }, o).status == "conversation_unverified", "name_not_identity");
            Need(Observe(true, false, new List<Fact>(), o).status == "chat_only", "chat_not_landing");
            Need(Observe(true, true, new List<Fact> { f, f }, o).status == "landing_ambiguous", "repeated_candidate");
            Need(Observe(true, false, new List<Fact> { f }, o).status == "highlight_unverified", "visible_not_highlight");
            var missing = new Fact
            {
                Parts = f.Parts,
                Time = f.Time
            };
            Need(Matches(new List<Fact> { missing }, o, true).Count == 0, "missing_date");
            var excerpt = new Fact
            {
                Parts = new[]
                {
                    "合成发送者",
                    "合成正文另有内容"
                },
                Date = f.Date,
                Time = f.Time
            };
            Need(!Body(excerpt, o), "substring_not_full_body");
            f.Parts = new[] { o.Sender, "2026/11/30 12:34:23", o.Text };
            Need(Matches(new List<Fact> { f }, o, true).Count == 0, "different_second_despite_one_local_match");
            f.Parts = new[] { o.Sender, "2026/11/30 12:34", o.Text };
            o.Complete = false;
            Need(!UniqueArchive(o), "incomplete_archive");
            o.Complete = true;
            o.MatchCount = 2;
            Need(!UniqueArchive(o), "same_minute_duplicate");
            o.SecondCount = 1;
            Need(!CompatibleSecond(f, o), "minute_only_does_not_disambiguate");
            f.Parts = new[] { o.Sender, "2026/11/30 12:34:22", o.Text };
            Need(Matches(new List<Fact> { f }, o, true).Count == 1, "different_seconds");
            o.SecondCount = 2;
            Need(Matches(new List<Fact> { f }, o, true).Count == 0, "same_second_duplicate");
            var data = new Dictionary<string, object> { { "schema_version", 1 }, { "archive_verified", true }, { "client_verified", false } };
            o.NameCount = 1;
            ExpectRefusal(o, data, "message_ambiguous");
            o.SecondCount = 1;
            o.NameCount = 2;
            ExpectRefusal(o, data, "conversation_unverified");
            o.NameCount = 1;
            CheckSource(o, data);
            data["client_verified"] = true;
            ExpectRefusal(o, data, "source_unverified");
            data["client_verified"] = false;
            o.Kind = "forward";
            ExpectRefusal(o, data, "source_unverified");
            data["nested_path"] = "/1/0";
            ExpectRefusal(o, data, "source_unverified");
            data["has_inner_text"] = true;
            CheckSource(o, data);
            data["nested_path"] = "/1/-1";
            ExpectRefusal(o, data, "source_unverified");
            data["nested_path"] = "quote";
            ExpectRefusal(o, data, "source_unverified");
            o.Kind = "quote";
            CheckSource(o, data);
            data["nested_path"] = "";
            ExpectRefusal(o, data, "source_unverified");
            o.Kind = "forward";
            o.Text = "合成转发标题";
            f.Parts = new[]
            {
                "合成发送者",
                "合成转发标题", "聊天记录"
            };
            Need(Body(f, o) && !UniqueArchive(o), "forward_title_duplicate");
            DateTime? d;
            TimeSpan? t;
            Need(!IsTimeLabel("11月30日 12:34", out d, out t), "no_invented_year");
            Need(IsTimeLabel("2026-11-30 12:34", out d, out t) && d == new DateTime(2026, 11, 30), "absolute_date");
            return new Answer("offline_pass", "来源歧义、转发路径和候选落点反例通过。搜索结果、打开聊天和可见气泡均未认作高亮。未调用微信。");
        }

        public static string Run(string json, bool offline)
        {
            try
            {
                if (offline)
                    return Json().Serialize(Offline());
                var r = Map(Json().DeserializeObject(json));
                if (r == null)
                    throw new Stop("invalid_request", "输入必须是单个 JSON 对象。");
                var data = Map(Get(r, "source"));
                var source = ParseOrigin(data);
                CheckSource(source, data);
                using (var s = new Session(r, source))
                {
                    try
                    {
                        return Json().Serialize(s.Run());
                    }
                    catch (Stop e)
                    {
                        return Json().Serialize(new Answer(e.Status, e.Message));
                    }
                    catch
                    {
                        return Json().Serialize(new Answer("uia_error", "公开 UIA 在“" + s.Stage + "”阶段读取失败，未操作微信。"));
                    }
                }
            }
            catch (Stop e)
            {
                return Json().Serialize(new Answer(e.Status, e.Message));
            }
            catch
            {
                return Json().Serialize(new Answer("invalid_or_unavailable", "输入、进程或系统公开 UIA 环境无法核实；未输出私人内容。"));
            }
        }
    }
}
