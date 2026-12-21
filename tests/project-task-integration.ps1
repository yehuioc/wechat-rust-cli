[CmdletBinding(DefaultParameterSetName = 'Archive')]
param(
    [Parameter(ParameterSetName = 'Archive')]
    [string]$AgendaPath = 'data/agenda/agenda.json',
    [Parameter(Mandatory, ParameterSetName = 'Archive')]
    [ValidateNotNullOrEmpty()]
    [string]$ProjectName,
    [Parameter(ParameterSetName = 'Archive')]
    [string[]]$ProjectAlias = @(),
    [Parameter(Mandatory, ParameterSetName = 'SelfTest')]
    [switch]$SelfTest
)

# 只核对已落盘的日程和精确引用的本地归档；不刷新来源、不启动微信、不发送。
# 输出只含数量和匿名位置，不输出项目名、正文、联系人或消息标识。
$ErrorActionPreference = 'Stop'
$project = (Get-Item -LiteralPath (Split-Path -Parent $PSScriptRoot)).FullName
$agenda = if ([IO.Path]::IsPathRooted($AgendaPath)) { $AgendaPath } else { Join-Path $project $AgendaPath }
$archive = Join-Path $project 'data/wechat.sqlite3'
foreach ($path in $(if (-not $SelfTest) { @($agenda, $archive) })) {
    $resolved = (Get-Item -LiteralPath $path -ErrorAction Stop).FullName
    if (-not $resolved.StartsWith($project + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'E_INTEGRATION_PATH: 验收输入必须位于当前项目内'
    }
    $item = Get-Item -LiteralPath $resolved -Force
    while ($item.FullName -ne $project) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'E_INTEGRATION_PATH: 输入路径包含链接或联接' }
        $item = if ($item -is [IO.DirectoryInfo]) { $item.Parent } else { $item.Directory }
        if ($null -eq $item) { throw 'E_INTEGRATION_PATH: 无法确认输入边界' }
    }
}
if (-not $SelfTest) { $agenda = (Get-Item -LiteralPath $agenda).FullName }
$python = (Get-Command python -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$pythonSource = @'
import datetime as dt
import json
import pathlib
import re
import sqlite3
import sys
import xml.etree.ElementTree as ET

CHINA = dt.timezone(dt.timedelta(hours=8))


def normalized(value):
    # Whitespace and removed URLs are presentation changes made by agenda excerpts.
    value = re.sub(r'https?://[^\s\u3000<>]+', '', str(value or ''))
    return re.sub(r'\s+', '', value)


def xml(value):
    value = str(value or '').rstrip('\0')
    if len(value) > 16 * 1024 * 1024 or '\0' in value or re.search(r'<!DOCTYPE|<!ENTITY', value, re.I):
        raise ValueError('XML_UNSAFE')
    return ET.fromstring(value)


def child(node, *names):
    return next((entry for entry in node if entry.tag in names), None)


def text(node, name):
    entry = node.find(name)
    return ''.join(entry.itertext()) if entry is not None else ''


def record_root(node):
    if node.tag == 'recordinfo':
        return node
    direct = child(node, 'recordinfo')
    if direct is not None:
        return direct
    wrapper = child(node, 'recordxml')
    if wrapper is not None:
        direct = child(wrapper, 'recordinfo')
        if direct is not None:
            return direct
    value = ''.join(node.itertext()).strip()
    if value.startswith('<'):
        decoded = xml(value)
        return decoded if decoded.tag == 'recordinfo' else child(decoded, 'recordinfo')
    return None


def origin_body(message, nested_path, *, include_precision=False):
    body = str(message.get('text') or '')
    timestamp = message.get('timestamp_ms')
    if not nested_path and message.get('kind') == 'image':
        return '', timestamp
    if not nested_path and (message.get('kind') == 'text' or not body.lstrip().startswith('<')):
        return body, timestamp
    doc = xml(body)
    app = doc if doc.tag == 'appmsg' else doc.find('appmsg')
    if app is None:
        raise ValueError('BODY_UNAVAILABLE')
    if not nested_path:
        return text(app, 'title'), timestamp
    if not re.fullmatch(r'(?:/\d+){1,8}', nested_path) or text(app, 'type') != '19':
        raise ValueError('NESTED_PATH_INVALID')
    wrapper = child(app, 'recordinfo', 'recorditem', 'recordxml')
    if wrapper is None:
        raise ValueError('NESTED_BODY_UNAVAILABLE')
    parts = [int(part) for part in nested_path.split('/')[1:]]
    for position, index in enumerate(parts):
        root = record_root(wrapper)
        if root is None:
            raise ValueError('NESTED_BODY_UNAVAILABLE')
        records = root.findall('datalist/dataitem')
        if index >= len(records):
            raise ValueError('NESTED_PATH_INVALID')
        item = records[index]
        if position + 1 < len(parts):
            wrapper = child(item, 'recordinfo', 'recorditem', 'recordxml')
            if wrapper is None:
                raise ValueError('NESTED_PATH_INVALID')
            continue
        if item.get('datatype') != '1':
            raise ValueError('NESTED_BODY_UNAVAILABLE')
        seconds = text(item, 'srcMsgCreateTime')
        precision = 1000
        if seconds.isdigit() and 0 < int(seconds) < 4102444800:
            timestamp = int(seconds) * 1000
        elif text(item, 'sourcetime'):
            try:
                raw = text(item, 'sourcetime')
                local = dt.datetime.fromisoformat(raw)
                if not re.search(r'\d{1,2}:\d{2}:\d{2}', raw):
                    precision = 60000 if re.search(r'\d{1,2}:\d{2}', raw) else None
                timestamp = int(local.replace(tzinfo=CHINA).timestamp() * 1000)
            except ValueError:
                timestamp = None
        else:
            timestamp = None
        if include_precision:
            return text(item, 'datadesc'), timestamp, precision
        return text(item, 'datadesc'), timestamp
    raise ValueError('BODY_UNAVAILABLE')


def attachment_name(message):
    if message.get('kind') != 'other' or not str(message.get('text') or '').lstrip().startswith('<'):
        return None
    try:
        doc = xml(message['text'])
        app = doc if doc.tag == 'appmsg' else doc.find('appmsg')
        if app is not None and text(app, 'type') == '6':
            return text(app, 'title')
    except (ValueError, ET.ParseError):
        pass
    return None


def mentioned_dates(value, reference):
    found = set()
    pattern = r'(?<!\d)(?:(20\d{2})\s*[-年/.]\s*)?(1[0-2]|0?[1-9])\s*[月/.-]\s*(3[01]|[12]\d|0?[1-9])(?!\d)'
    for match in re.finditer(pattern, value):
        year, month, day = match.groups()
        years = [int(year)] if year else ([reference.year - 1, reference.year, reference.year + 1] if reference else [])
        candidates = []
        for number in years:
            try:
                candidates.append(dt.date(number, int(month), int(day)))
            except ValueError:
                pass
        if candidates:
            found.add(min(candidates, key=lambda date: abs((date - reference.date()).days)) if not year else candidates[0])
    if reference:
        for match in re.finditer(r'(?<![\d月])(3[01]|[12]\d|0?[1-9])\s*[日号]', value):
            try:
                found.add(dt.date(reference.year, reference.month, int(match[1])))
            except ValueError:
                pass
        for label, days in [('今天', 0), ('今晚', 0), ('明天', 1), ('明晚', 1), ('后天', 2)]:
            if label in value:
                found.add(reference.date() + dt.timedelta(days=days))
        for match in re.finditer(r'(下下|下|本|这|上)?(?:周|星期)([一二三四五六日天])', value):
            week, day = match.groups()
            weekday = '一二三四五六日'.index('日' if day == '天' else day)
            offset = ((weekday - reference.weekday()) % 7) if not week else (weekday - reference.weekday() + {'上': -7, '本': 0, '这': 0, '下': 7, '下下': 14}[week])
            found.add(reference.date() + dt.timedelta(days=offset))
    return found


def mentioned_times(value):
    found = set()
    pattern = r'(?<!\d)(凌晨|上午|中午|下午|傍晚|晚上)?\s*([01]?\d|2[0-3])\s*(?:[:：]([0-5]\d)(?!\d)|[点时](?:([0-5]?\d)\s*分?|(半))?)'
    for match in re.finditer(pattern, value):
        part, hour, minute, point, half = match.groups()
        hour, minute = int(hour), 30 if half else int(minute or point or 0)
        if part in ('下午', '傍晚', '晚上') and hour < 12:
            hour += 12
        if part == '凌晨' and hour == 12:
            hour = 0
        if part == '中午' and hour in (1, 2):
            hour += 12
        found.add(f'{hour:02d}:{minute:02d}')
    return found


def demo_completion(records):
    # 只使用按账号、会话和消息 ID 重新读出的归档事实。没有正文的图片只核实身份，不推断画面。
    private = [m for kind, m in records if kind == 'friend']
    group = [m for kind, m in records if kind == 'group']
    if len(private) != 2 or not group or len(private) + len(group) != len(records):
        return None
    request, promise = private
    body = request.get('text') or ''
    if (request.get('direction') != 'incoming' or promise.get('direction') != 'outgoing'
            or request['kind'] != 'text' or promise['kind'] != 'text'
            or request['conversation_id'] != promise['conversation_id']
            or not 0 < promise['timestamp_ms'] - request['timestamp_ms'] <= 7200000
            or not re.search(r'截.{0,16}[图屏]', body) or '群' not in body
            or not re.search(r'说|介绍|讲|描述|解释', body)
            or not re.search(r'发|截', promise.get('text') or '')
            or re.search(r'不|没发|[?？]', promise.get('text') or '')):
        return None
    if (len({m['account_id'] for _, m in records}) != 1
            or len({m['conversation_id'] for m in group}) != 1
            or any(m.get('direction') != 'outgoing' for m in group)
            or len({dt.datetime.fromtimestamp(m['timestamp_ms']/1000, CHINA).date() for _, m in records}) != 1):
        return None
    images = [m for m in group if m.get('kind') == 'image']
    descriptions = [m for m in group if m.get('kind') == 'text']
    if not images or not descriptions or len(images) + len(descriptions) != len(group):
        return None
    first, last = min(m['timestamp_ms'] for m in images), max(m['timestamp_ms'] for m in images)
    if (first <= promise['timestamp_ms'] or last-first > 60000
            or any(not last <= m['timestamp_ms'] <= first + 180000 for m in descriptions)):
        return None
    content = ' '.join(m.get('text') or '' for m in descriptions)
    if not re.search(r'回复|回答|答复|答案|返回|结果|显示|展示|呈现|跳转|反馈|生成|提示|成功|完成|加载', content):
        return None
    if re.search(r'几张|多张', body) and len(images) < 2:
        return None
    if re.search(r'(回答|回复|操作|加载|查询|检索|上传|提交)前.{0,8}\1中.{0,8}\1(?:后|完|结束)', body) and len(images) < 3:
        return None
    if re.search(r'艾特|[@＠]', body):
        targets = re.findall(r'(?:艾特|[@＠])(?:一下|下)?\s*([\w-]+?)(?=(?:看一?下|一?下)?(?:[，,。；;！!\s、）)]|$))', body)
        actual = re.findall(r'(?:^|[\s，,。；;！!])[@＠]\s*([\w-]+)(?=[\s，,。；;！!]|$)', content)
        if not targets or len(actual) != len(set(targets)) or len(re.findall(r'[@＠]', content)) != len(actual):
            return None
        hits = []
        for name in set(targets):
            teacher = re.fullmatch(r'([\u4e00-\u9fff]{2,6})(?:老师|导师|教授)', name)
            matched = [person for person in actual if person == name or (teacher and person == teacher[1])]
            if len(matched) != 1 or matched[0] in hits:
                return None
            hits.extend(matched)
    return max(m['timestamp_ms'] for m in descriptions)


def verify(agenda, connection, project_name, project_aliases=()):
    issues, counts = [], dict(tasks=0, origins=0, verified_origins=0, group_conversations=0,
                             private_conversations=0, dated_tasks=0, date_supported_tasks=0,
                             undated_tasks=0, timed_tasks=0, deadline_review_tasks=0,
                             meeting_time_candidates=0, member_submission_candidates=0,
                             final_submission_candidates=0, outgoing_file_origins=0,
                             outgoing_group_report_file_origins=0, filename_date_origins=0,
                             submitted_cards=0, submitted_with_later_outgoing_file=0,
                             submitted_with_demo_batch=0, outgoing_image_origins=0,
                             submitted_cards_with_unconfirmed_deadline=0,
                             submitted_without_completion_evidence=0,
                             open_cards_with_later_matching_outgoing_file=0)
    def fail(code, task=None, origin=None):
        issue = {'code': code}
        if task is not None:
            issue['task'] = task
        if origin is not None:
            issue['origin'] = origin
        issues.append(issue)
    all_tasks = agenda.get('project_tasks')
    if not isinstance(all_tasks, list):
        fail('PROJECT_TASKS_MISSING')
        return {'passed': False, 'archive_checks_passed': False, 'counts': counts, 'issues': issues}
    selected = [task for task in all_tasks if isinstance(task, dict) and task.get('project') == project_name]
    counts['tasks'] = len(selected)
    if not selected:
        fail('PROJECT_TASKS_EMPTY')
    ids, sources = set(), {}
    for number, task in enumerate(selected, 1):
        identifier = task.get('id')
        if not isinstance(identifier, str) or not identifier or identifier in ids:
            fail('TASK_ID_INVALID_OR_DUPLICATE', number)
        ids.add(identifier if isinstance(identifier, str) else '')
        if not str(task.get('title') or '').strip() or not str(task.get('next_step') or '').strip():
            fail('TASK_ACTION_MISSING', number)
        if task.get('ownership') not in ('mine', 'review'):
            fail('TASK_OWNERSHIP_UNCLEAR', number)
        origins = task.get('origins')
        if not isinstance(origins, list) or not origins:
            fail('TASK_ORIGINS_MISSING', number)
            origins = []
        evidence, dates, times, seen_origins = [], set(), set(), set()
        completions, file_completions, requests = [], [], []
        direct_requests, group_copies, direct_files = [], [], []
        delivery = str(task.get('title') or '').split(' · ')[-1]
        is_package = bool(re.fullmatch(r'打包提交.*(?:代码|源码)', delivery))
        is_issues = delivery == '整理问题清单'
        is_demo = delivery == '演示截图和说明'
        demo_records = []
        def project_named(value):
            return any(normalized(label).casefold() in normalized(value).casefold()
                       for label in (project_name, *project_aliases) if normalized(label))
        for ordinal, origin in enumerate(origins, 1):
            counts['origins'] += 1
            if not isinstance(origin, dict):
                fail('ORIGIN_INVALID', number, ordinal)
                continue
            key = tuple(origin.get(field) for field in ('account', 'conversation_id', 'message_id'))
            if not all(isinstance(part, str) and part.strip() for part in key):
                fail('ORIGIN_IDENTITY_MISSING', number, ordinal)
                continue
            if task.get('account') and task['account'] != key[0]:
                fail('ORIGIN_ACCOUNT_MISMATCH', number, ordinal)
                continue
            nested = str(origin.get('nested_path') or '')
            if (*key, nested) in seen_origins:
                fail('ORIGIN_DUPLICATE', number, ordinal)
            seen_origins.add((*key, nested))
            row = connection.execute('SELECT ts,json FROM messages WHERE account=? AND conversation=? AND id=?', key).fetchone()
            if row is None:
                fail('ORIGIN_MESSAGE_MISSING', number, ordinal)
                continue
            message = json.loads(row[1])
            if tuple(message.get(field) for field in ('account_id', 'conversation_id', 'id')) != key:
                fail('ORIGIN_MESSAGE_IDENTITY_MISMATCH', number, ordinal)
                continue
            timestamp = origin.get('outer_timestamp_ms', origin.get('timestamp_ms'))
            if not isinstance(timestamp, int) or timestamp != row[0] or timestamp != message.get('timestamp_ms'):
                fail('ORIGIN_OUTER_TIMESTAMP_MISMATCH', number, ordinal)
                continue
            origin_issue_start = len(issues)
            for origin_field, message_field in [('outer_direction', 'direction'), ('direction', 'direction'), ('outer_sender_id', 'sender_id')]:
                if origin.get(origin_field) and origin[origin_field] != message.get(message_field):
                    fail('ORIGIN_SENDER_MISMATCH', number, ordinal)
            conversation = connection.execute('SELECT json FROM conversations WHERE account=? AND id=?', key[:2]).fetchone()
            if conversation is None:
                fail('ORIGIN_CONVERSATION_MISSING', number, ordinal)
                continue
            identity = json.loads(conversation[0])
            if identity.get('account_id') != key[0] or identity.get('id') != key[1] or identity.get('identity_verified') is not True:
                fail('ORIGIN_CONVERSATION_UNVERIFIED', number, ordinal)
                continue
            source = sources.setdefault(key[:2], {'source': len(sources) + 1, 'kind': identity.get('kind'),
                                                  'referenced_origins': 0, 'verified_origins': 0})
            source['referenced_origins'] += 1
            try:
                if nested:
                    body, sent_ms, precision = origin_body(message, nested, include_precision=True)
                else:
                    body, sent_ms = origin_body(message, nested)
            except (ValueError, ET.ParseError, TypeError):
                fail('ORIGIN_BODY_UNAVAILABLE', number, ordinal)
                continue
            expected = dt.datetime.fromtimestamp(sent_ms / 1000, CHINA) if sent_ms is not None else None
            if expected is None or origin.get('sent_at') != expected.strftime('%Y-%m-%d %H:%M %z')[:-2] + ':' + expected.strftime('%z')[-2:]:
                fail('ORIGIN_SENT_AT_MISMATCH', number, ordinal)
            excerpt = str(origin.get('excerpt', origin.get('source')) or '')
            is_image = not nested and message.get('kind') == 'image'
            if is_image:
                if (origin.get('message_kind') != 'image' or excerpt or origin.get('source')
                        or identity.get('kind') != 'group' or message.get('direction') != 'outgoing'):
                    fail('ORIGIN_IMAGE_METADATA_MISMATCH', number, ordinal)
                    continue
            elif origin.get('message_kind') == 'image' or not normalized(excerpt) or normalized(excerpt) not in normalized(body):
                fail('ORIGIN_EXCERPT_MISMATCH', number, ordinal)
                continue
            if len(issues) == origin_issue_start:
                name = attachment_name(message)
                if origin.get('message_kind') == 'file' or origin.get('attachment_name'):
                    if name is None or (origin.get('attachment_name') and origin['attachment_name'] != name):
                        fail('ORIGIN_ATTACHMENT_METADATA_MISMATCH', number, ordinal)
                        continue
                counts['verified_origins'] += 1
                source['verified_origins'] += 1
                if is_demo and not nested:
                    demo_records.append((identity.get('kind'), message))
                if is_image:
                    counts['outgoing_image_origins'] += 1
                    continue
                if name is not None:
                    if message.get('direction') == 'outgoing':
                        counts['outgoing_file_origins'] += 1
                        counts['outgoing_group_report_file_origins'] += int('小组周报' in name)
                    if re.search(r'20\d{2}[-./年]?\d{1,2}[-./月]?\d{1,2}|\d{1,2}[-./月]\d{1,2}', name):
                        counts['filename_date_origins'] += 1
                    deliverables = re.findall(r'周报|月报|日报|报告|方案|材料|代码|PPT|论文', delivery, re.I)
                    same_project = project_named(name)
                    same_delivery = bool(deliverables) and any(token.casefold() in name.casefold() for token in deliverables)
                    if is_package or is_issues:
                        if not nested and identity.get('kind') == 'friend' and message.get('direction') == 'outgoing':
                            direct_files.append((key[:2], timestamp, name))
                    elif message.get('direction') == 'outgoing' and same_project and same_delivery:
                        completions.append(timestamp)
                        file_completions.append(timestamp)
                    # An attachment's title is not a sent date or a deadline.
                    continue
                evidence.append(excerpt)
                dates.update(mentioned_dates(excerpt, expected))
                times.update(mentioned_times(excerpt))
                if nested:
                    # 转发人和转发时间不代表私聊中的发送人和提交时间。
                    if identity.get('kind') == 'group' and precision and sent_ms is not None:
                        group_copies.append((key[0], sent_ms, body.strip(), precision))
                        if re.search(r'提交|交齐|交给|发给|发我|周报|月报|日报|截止|补交|重交', excerpt):
                            requests.append(sent_ms)
                    continue
                if (is_package or is_issues) and identity.get('kind') == 'friend' and message.get('direction') == 'incoming':
                    requested = (is_package and re.search(r'代码|源码', body) and '打包' in body
                                 and re.search(r'发给我|发我|传给我|给我|提交', body)) or (
                                 is_issues and re.search(r'整理(?:出|一份|一下)?问题清单', body))
                    if requested and not re.search(r'取消|不必|不用|不要|无需|不需要|[?？]|建议|如果|能否', body):
                        direct_requests.append((key[:2], timestamp, body.strip()))
                        requests.append(timestamp)
                negative = re.search(r'还没|尚未|未提交|没提交|没交|没发|待提交|准备提交|打算提交', excerpt)
                outgoing_confirmation = message.get('direction') == 'outgoing' and re.search(r'已交|已发|已提交|提交了|交了|发了', excerpt)
                receipt = identity.get('kind') == 'friend' and message.get('direction') == 'incoming' and re.search(r'收到你|你.{0,12}(?:发|交|提交).{0,20}(?:收到|看过)', excerpt)
                if not negative and (outgoing_confirmation or receipt):
                    completions.append(timestamp)
                elif message.get('direction') == 'incoming' and re.search(r'提交|交齐|交给|发给|发我|周报|月报|日报|截止|补交|重交', excerpt):
                    requests.append(timestamp)
        # 逐条用库中 type 6 标题和同一好友之前的要求核对。不信任任务的提交标签或外层转发方向。
        for chat, stamp, name in direct_files:
            if re.search(r'模板|样例|示例|参考|空表|备份|草稿|旧版|未完成|项目文档', name):
                continue
            prior = [(when, body) for sender, when, body in direct_requests
                     if sender == chat and 0 < stamp - when <= 12 * 3600 * 1000]
            if len(prior) != 1:
                continue
            when, body = prior[0]
            if is_package:
                if not (project_named(name) and re.search(r'前后端|前端|后端|代码|源码|工程|source|src', name, re.I)
                        and re.search(r'\.(zip|7z|rar|tar\.gz)$', name, re.I)):
                    continue
            else:
                mirrored = any(owner == chat[0] and ms // unit == when // unit and original == body
                               for owner, ms, original, unit in group_copies)
                if not ((project_named(body) or mirrored) and re.search(r'问题清单.*\.(xlsx?|csv|ods|docx?|pdf)$', name, re.I)
                        and (re.fullmatch(r'问题清单[\d._()（） v年月日-]*\.(xlsx?|csv|ods|docx?|pdf)', name, re.I)
                             or project_named(name))):
                    continue
            completions.append(stamp)
            file_completions.append(stamp)
        if task.get('date'):
            counts['dated_tasks'] += 1
            try:
                value = dt.date.fromisoformat(task['date'])
            except (ValueError, TypeError):
                fail('DEADLINE_DATE_INVALID', number)
            else:
                if value in dates:
                    counts['date_supported_tasks'] += 1
                else:
                    fail('DEADLINE_DATE_UNSUPPORTED', number)
        else:
            counts['undated_tasks'] += 1
        if task.get('time'):
            counts['timed_tasks'] += 1
            if not task.get('date') or not re.fullmatch(r'(?:[01]\d|2[0-3]):[0-5]\d', str(task['time'])):
                fail('DEADLINE_TIME_INVALID', number)
            elif task['time'] not in times:
                fail('DEADLINE_TIME_UNSUPPORTED', number)
        if is_demo:
            stamp = demo_completion(demo_records)
            completions = [] if stamp is None else [stamp]
            if stamp is not None and task.get('evidence_status') == 'submitted':
                counts['submitted_with_demo_batch'] += 1
        latest_request = max(requests, default=-1)
        later_files = [stamp for stamp in file_completions if stamp >= latest_request]
        if task.get('evidence_status') == 'submitted':
            counts['submitted_cards'] += 1
            counts['submitted_cards_with_unconfirmed_deadline'] += int(not task.get('date'))
            if later_files:
                counts['submitted_with_later_outgoing_file'] += 1
            if not any(stamp >= latest_request for stamp in completions):
                counts['submitted_without_completion_evidence'] += 1
                fail('SUBMITTED_WITHOUT_LATER_COMPLETION_EVIDENCE', number)
        elif task.get('evidence_status') == 'open' and later_files:
            counts['open_cards_with_later_matching_outgoing_file'] += 1
        # These are competing explanations, not an attribution of the user's deadline.
        # Without an explicit reviewed role the test keeps deadline meaning unverified.
        combined = '\n'.join(evidence)
        if re.search(r'会议|开会|答辩|路演|评审|培训', combined):
            counts['meeting_time_candidates'] += 1
        if re.search(r'成员|组员|每人|各位|大家|同学', combined) and re.search(r'提交|交给|交齐|发给|发我|补齐|上传', combined):
            counts['member_submission_candidates'] += 1
        if re.search(r'最终|负责人|队长|上报|汇总', combined) and re.search(r'截止|最迟|之前|前|提交|上传', combined):
            counts['final_submission_candidates'] += 1
        counts['deadline_review_tasks'] += 1
    counts['group_conversations'] = sum(source['kind'] == 'group' for source in sources.values())
    counts['private_conversations'] = sum(source['kind'] == 'friend' for source in sources.values())
    if selected and not counts['group_conversations']:
        fail('GROUP_EVIDENCE_MISSING')
    if selected and not counts['private_conversations']:
        fail('PRIVATE_EVIDENCE_MISSING')
    return {'passed': not issues, 'archive_checks_passed': not issues, 'counts': counts,
            'sources': list(sources.values()), 'issues': issues,
            'deadline_meaning_verified': False,
            'boundary': 'archive_identity_time_excerpt_and_date_support_only; ownership_and_deadline_meaning_require_review'}


def selftest():
    import copy
    connection = sqlite3.connect(':memory:')
    connection.executescript('CREATE TABLE conversations(account,id,json); CREATE TABLE messages(account,conversation,id,ts,json);')
    for chat, kind in [('group', 'group'), ('direct', 'friend')]:
        connection.execute('INSERT INTO conversations VALUES(?,?,?)', ('a', chat, json.dumps(
            {'account_id': 'a', 'id': chat, 'identity_verified': True, 'kind': kind})))
    base = int(dt.datetime(2026, 11, 30, 10, tzinfo=CHINA).timestamp() * 1000)
    def add(chat, identifier, body, offset=0, kind='text', direction='incoming'):
        message = {'account_id': 'a', 'conversation_id': chat, 'id': identifier,
                   'timestamp_ms': base + offset, 'kind': kind, 'direction': direction,
                   'text': body, 'sender_id': 'self' if direction == 'outgoing' else 'sender'}
        connection.execute('INSERT INTO messages VALUES(?,?,?,?,?)', ('a', chat, identifier, base + offset, json.dumps(message)))
        origin = {'account': 'a', 'conversation_id': chat, 'message_id': identifier,
                  'timestamp_ms': base + offset, 'direction': direction, 'source': origin_body(message, '')[0],
                  'sent_at': dt.datetime.fromtimestamp((base + offset) / 1000, CHINA).strftime('%Y-%m-%d %H:%M +08:00')}
        if kind == 'other':
            origin.update(message_kind='file', attachment_name=attachment_name(message))
        return origin
    group = add('group', 'g', '周报请于12月3日18:00前提交')
    reminder = add('direct', 'd', '请你提交示例大学小管家小组周报', 1000)
    file = add('direct', 'f', '<msg><appmsg><type>6</type><title>校园小管家-11.26小组周报.docx</title></appmsg></msg>', 2000, 'other', 'outgoing')
    task = {'id': 't', 'project': '示例大学小管家', 'title': '示例大学小管家 · 周报',
            'next_step': '核对回执', 'ownership': 'mine', 'evidence_status': 'submitted',
            'date': None, 'time': None, 'origins': [group, reminder, file]}
    cases = []
    def run(value, aliases=('校园小管家',)):
        return verify({'project_tasks': [value]}, connection, '示例大学小管家', aliases)
    def check(condition, name):
        if not condition:
            raise ValueError(name)
        cases.append(name)
    result = run(task)
    check(result['passed'] and result['counts']['submitted_with_later_outgoing_file'] == 1
          and result['counts']['submitted_cards_with_unconfirmed_deadline'] == 1,
          'REMINDER_THEN_OUTGOING_FILE_WITH_OLDER_FILENAME_DATE')
    check(not run(task, ())['passed'], 'UNCONFIRMED_PROJECT_ALIAS_CANNOT_CLOSE_TASK')
    for field, value, code in [('message_id', 'absent', 'ORIGIN_MESSAGE_MISSING'),
                               ('timestamp_ms', 0, 'ORIGIN_OUTER_TIMESTAMP_MISMATCH'),
                               ('source', '编造摘录', 'ORIGIN_EXCERPT_MISMATCH'),
                               ('sent_at', '2026-11-30 12:00 +08:00', 'ORIGIN_SENT_AT_MISMATCH'),
                               ('direction', 'outgoing', 'ORIGIN_SENDER_MISMATCH')]:
        changed = copy.deepcopy(task)
        changed['origins'][0][field] = value
        check(code in [issue['code'] for issue in run(changed)['issues']], code)
    changed = copy.deepcopy(task)
    changed['date'] = '2026-11-26'
    check('DEADLINE_DATE_UNSUPPORTED' in [issue['code'] for issue in run(changed)['issues']], 'FILENAME_DATE_IS_NOT_A_DEADLINE')
    changed['date'], changed['time'] = '2026-12-03', '18:00'
    check(run(changed)['passed'], 'DATE_AND_TIME_FROM_MESSAGE_SUPPORTED')
    changed = copy.deepcopy(task)
    changed['origins'][-1]['attachment_name'] = '另一个附件.docx'
    check('ORIGIN_ATTACHMENT_METADATA_MISMATCH' in [issue['code'] for issue in run(changed)['issues']], 'FILE_NAME_MUST_MATCH_ORIGINAL_XML')
    changed = copy.deepcopy(task)
    changed['evidence_status'] = 'open'
    check(run(changed)['counts']['open_cards_with_later_matching_outgoing_file'] == 1, 'UNREFLECTED_OUTGOING_FILE_IS_VISIBLE_IN_REPORT')
    later = add('direct', 'later', '请你重新提交示例大学小管家周报', 3000)
    changed = copy.deepcopy(task)
    changed['origins'].append(later)
    check('SUBMITTED_WITHOUT_LATER_COMPLETION_EVIDENCE' in [issue['code'] for issue in run(changed)['issues']], 'LATER_REMINDER_INVALIDATES_EARLIER_COMPLETION')
    changed = copy.deepcopy(task)
    changed['origins'] = [group]
    check('PRIVATE_EVIDENCE_MISSING' in [issue['code'] for issue in run(changed)['issues']], 'MISSING_PRIVATE_PROJECT_EVIDENCE_IS_NOT_SUCCESS')
    nested = '<msg><appmsg><type>19</type><recordinfo><datalist><dataitem datatype="1"><datadesc>嵌套原文</datadesc><srcMsgCreateTime>1796004000</srcMsgCreateTime></dataitem></datalist></recordinfo></appmsg></msg>'
    check(origin_body({'text': nested, 'kind': 'other'}, '/0') == ('嵌套原文', 1796004000000), 'EXACT_FORWARD_PATH_AND_SOURCE_TIME')
    request = add('direct', 'pack', '请把代码打包发给我', 1000)
    archive = add('direct', 'zip', '<msg><appmsg><type>6</type><title>校园小管家-前后端.zip</title></appmsg></msg>', 2000, 'other', 'outgoing')
    package = dict(task, title='示例大学小管家 · 打包提交代码', origins=[group, request, archive])
    check(run(package)['passed'], 'PACKAGE_NEEDS_DIRECT_REQUEST_AND_PROJECT_FILE')
    check(not run(package, ())['passed'], 'PACKAGE_REQUIRES_VERIFIED_ALIAS')
    issue = add('direct', 'issue', '示例大学小管家请整理出问题清单', 1000)
    sheet = add('direct', 'sheet', '<msg><appmsg><type>6</type><title>问题清单_1.xlsx</title></appmsg></msg>', 2000, 'other', 'outgoing')
    checklist = dict(task, title='示例大学小管家 · 整理问题清单', origins=[group, issue, sheet])
    check(run(checklist)['passed'], 'ISSUE_REQUEST_BEFORE_FILE')
    check(not run(dict(checklist, origins=[group, request, sheet]))['passed'], 'UNRELATED_REQUEST_CANNOT_CONFIRM_SHEET')
    template = add('direct', 'template', '<msg><appmsg><type>6</type><title>问题清单模板.xlsx</title></appmsg></msg>', 2000, 'other', 'outgoing')
    check(not run(dict(checklist, origins=[group, issue, template]))['passed'], 'TEMPLATE_IS_NOT_DELIVERY')
    demo_request = add('direct', 'screen-request', '请把调用过程截几张图发群里，介绍一下，艾特甲导师。')
    promise = add('direct', 'promise', '行，我等下发', 1000, 'text', 'outgoing')
    images = [dict(add('group', 'img'+str(i), None, 2000, 'image', 'outgoing'), message_kind='image') for i in range(5)]
    explanation = add('group', 'description', '点击网页按钮后，显示运行结果。', 5000, 'text', 'outgoing')
    mention = add('group', 'mention', '@甲导师', 8000, 'text', 'outgoing')
    demo = dict(task, title='示例大学小管家 · 演示截图和说明', origins=[demo_request, promise, *images, explanation, mention])
    proof = run(demo)
    check(proof['passed'] and proof['counts']['outgoing_image_origins'] == 5 and
          proof['counts']['submitted_with_demo_batch'] == 1, 'SAME_SECOND_IMAGES_ARE_DISTINCT_ORIGINS')
    check(not run(dict(demo, origins=demo['origins'][:-1]))['passed'], 'MISSING_REQUESTED_MENTION')
    check(not run(dict(demo, origins=[demo_request, promise, *images, mention]))['passed'], 'MISSING_EXPLANATION')
    check(not run(dict(demo, origins=[demo_request, promise, images[0], images[0], explanation, mention]))['passed'], 'DUPLICATE_IMAGE')
    check(not run(dict(demo, origins=[demo_request, promise, dict(images[0], source='画面未经核实'), *images[1:], explanation, mention]))['passed'], 'NO_INVENTED_IMAGE_TEXT')
    addressed = add('direct', 'addressed', '请把调用过程截几张图发群里，介绍一下，艾特示例丙老师。')
    def with_mention(identifier, value):
        who = add('group', identifier, value, 8000, 'text', 'outgoing')
        return run(dict(demo, origins=[addressed, promise, *images, explanation, who]))
    check(with_mention('short-name', '@示例丙')['passed'], 'EXACT_NAME_WITHOUT_HONORIFIC')
    check(not with_mention('longer-name', '@示例丙丁')['passed'], 'NAME_SUBSTRING_NOT_ENOUGH')
    check(not with_mention('ambiguous', '@示例丙 @示例丙老师')['passed'], 'DUPLICATE_ADDRESSEE_AMBIGUOUS')
    connection.close()
    return {'passed': True, 'selftests': len(cases), 'cases': cases, 'archive_access': 'none; in-memory SQLite only'}


def main():
    sys.stdout.reconfigure(encoding='utf-8')
    if sys.argv[1:] == ['--self-test']:
        try:
            result = selftest()
        except Exception:
            result = {'passed': False, 'issues': [{'code': 'INTEGRATION_SELFTEST_FAILED'}]}
        print(json.dumps(result, ensure_ascii=False))
        return 0 if result['passed'] else 1
    agenda_path, archive_path, project_name, *project_aliases = sys.argv[1:]
    try:
        agenda = json.loads(pathlib.Path(agenda_path).read_text(encoding='utf-8-sig'))
        uri = pathlib.Path(archive_path).resolve().as_uri() + '?mode=ro'
        with sqlite3.connect(uri, uri=True, timeout=3) as connection:
            connection.execute('PRAGMA query_only=ON')
            connection.execute('BEGIN')
            result = verify(agenda, connection, project_name, project_aliases)
    except Exception:
        # Never print exception details: SQLite/JSON errors can contain private input.
        result = {'passed': False, 'issues': [{'code': 'INTEGRATION_INPUT_UNREADABLE'}]}
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
'@

$start = [Diagnostics.ProcessStartInfo]::new($python)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$start.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
$start.StandardOutputEncoding = [Text.Encoding]::UTF8
$start.StandardErrorEncoding = [Text.Encoding]::UTF8
foreach ($argument in @('-B', '-')) { $start.ArgumentList.Add($argument) }
if ($SelfTest) {
    $start.ArgumentList.Add('--self-test')
} else {
    foreach ($argument in @($agenda, $archive, $ProjectName)) { $start.ArgumentList.Add($argument) }
}
foreach ($alias in $ProjectAlias) {
    if ([string]::IsNullOrWhiteSpace($alias)) { throw 'E_INTEGRATION_ALIAS: 项目别名不能为空' }
    $start.ArgumentList.Add($alias)
}
$process = [Diagnostics.Process]::Start($start)
try {
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    $process.StandardInput.Write($pythonSource)
    $process.StandardInput.Close()
    $process.WaitForExit()
    $result = $stdout.GetAwaiter().GetResult()
    [void]$stderr.GetAwaiter().GetResult()
    if ([string]::IsNullOrWhiteSpace($result)) { throw 'E_INTEGRATION_FAILED: 独立核对未返回匿名结果' }
    $result
    if ($process.ExitCode -ne 0) { throw 'E_INTEGRATION_FAILED: 项目任务与归档核对未通过，参见匿名问题码' }
} finally {
    $process.Dispose()
}
