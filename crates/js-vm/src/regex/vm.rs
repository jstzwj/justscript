//! Execution: dispatch, Pike VM thread runner, and shared character helpers.

use super::*;
use super::parser::*;

// ---- Execution: dispatch ---------------------------------------------------

impl RegexProgram {
    /// Run the program against `input` starting at byte offset `start`.
    /// Tries each position from `start` onward (unanchored leftmost match).
    pub fn run(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let tape = regex_tape(input, self.unicode);
        let start_idx = tape.start_index_byte(start);
        self.run_from_tape(input, &tape, start_idx)
    }

    /// Run starting at an ECMAScript string index (UTF-16 code units).
    pub fn run_utf16(&self, input: &str, start: usize) -> Option<RegexMatch> {
        let tape = regex_tape(input, self.unicode);
        let start_idx = tape.start_index_utf16(start);
        self.run_from_tape(input, &tape, start_idx)
    }

    /// Run against an ECMAScript UTF-16 string without conflating lone
    /// surrogates with valid Unicode scalar values.
    pub fn run_js_string(&self, input: &JsString, start: usize) -> Option<RegexMatch> {
        let tape = regex_tape_js_string(input, self.unicode);
        let start_idx = tape.start_index_utf16(start);
        self.run_from_tape(input.as_str(), &tape, start_idx)
    }

    /// [`Self::run_js_string`] 的带 tape 缓存变体:同输入反复 exec(bench/
    /// split/replace 的常态)免 O(n) tape 重建。缓存为 thread-local 单槽
    /// (键含正则对象身份 + 输入身份 + unicode)——**刻意不放 RegExpData**:
    /// ExoticSlots 是函数对象(function_realm)的冷槽,任何尺寸增长都会
    /// 撑大全部函数对象的分配(实测内嵌 32B 使 Encrypt -8%)。bench 形态
    /// (少量正则对同串反复 exec)命中率极高;多正则/多输入场景 miss 时
    /// 退化为无缓存的现状,零伤害。
    pub fn run_js_string_cached(
        &self,
        input: &JsString,
        start: usize,
        re_obj_addr: usize,
    ) -> Option<RegexMatch> {
        thread_local! {
            static TAPE_CACHE: std::cell::RefCell<
                Option<((usize, usize, usize, bool), std::rc::Rc<RegexTape>)>,
            > = const { std::cell::RefCell::new(None) };
        }
        let units = input.code_units();
        let key = (
            re_obj_addr,
            units.as_ptr() as usize,
            units.len(),
            self.unicode,
        );
        let hit = TAPE_CACHE.with(|slot| {
            slot.borrow()
                .as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, tape)| tape.clone())
        });
        if let Some(tape) = hit {
            let start_idx = tape.start_index_utf16(start);
            return self.run_from_tape(input.as_str(), &tape, start_idx);
        }
        let tape = std::rc::Rc::new(regex_tape_js_string(input, self.unicode));
        let start_idx = tape.start_index_utf16(start);
        let result = self.run_from_tape(input.as_str(), &tape, start_idx);
        TAPE_CACHE.with(|slot| *slot.borrow_mut() = Some((key, tape)));
        result
    }

    fn run_from_tape(&self, input: &str, tape: &RegexTape, start: usize) -> Option<RegexMatch> {
        if self.needs_backtrack {
            self.run_backtrack(input, tape, start)
        } else {
            self.run_pike(input, tape, start)
        }
    }

    /// All non-overlapping matches in `input` from `start` onward (leftmost).
    /// Used by `String.prototype.replace` with the global flag.
    pub fn find_all(&self, input: &str, start: usize) -> Vec<RegexMatch> {
        let tape = regex_tape(input, self.unicode);
        let mut out = Vec::new();
        let mut cur = tape.start_index_byte(start);
        let mut prev = usize::MAX;
        while cur <= tape.chars.len() && cur != prev {
            prev = cur;
            match self.run_from_tape(input, &tape, cur) {
                None => break,
                Some(m) => {
                    let (s, e) = m.full_match().unwrap_or((cur, cur));
                    out.push(m);
                    cur = if e > s {
                        // byte offsets → tape indices for the next start
                        tape.start_index_byte(e)
                    } else {
                        // zero-width match: step one char forward
                        (cur + 1..=tape.chars.len())
                            .find(|&i| tape.byte_at(i) > tape.byte_at(cur))
                            .unwrap_or(tape.chars.len())
                    };
                }
            }
        }
        out
    }

    // ---- Pike VM (linear path) ---------------------------------------------

    fn run_pike(&self, input: &str, tape: &RegexTape, start: usize) -> Option<RegexMatch> {
        for s in start..=tape.chars.len() {
            // 懒捕获:主循环只跑纯 pc 线程定端点,捕获由 match_at 贪心
            // 重放恢复(与 Pike 同一 leftmost-greedy 语义;V8 irregexp
            // 同构——匹配成功后才有捕获)。端点校验不符(两引擎语义分歧
            // 的兜底)则回退全 caps Pike 老路径,以现状语义为准。
            if let Some(end) = self.pike_lazy_end(tape, s) {
                if self.num_groups == 0 {
                    let mut caps = vec![None; 2];
                    caps[0] = Some(s);
                    caps[1] = Some(end);
                    return Some(build_match(input, tape, &caps));
                }
                if let Some(caps) = self.replay_captures(&tape.chars, s) {
                    if caps.first() == Some(&Some(s)) && caps.get(1) == Some(&Some(end)) {
                        return Some(build_match(input, tape, &caps));
                    }
                }
                if let Some(m) = self.pike_chars_capturing(tape, s, input) {
                    return Some(m);
                }
                continue;
            }
        }
        None
    }

    /// 无捕获线程的 Pike 主循环:clist/nlist 是纯 pc 列表(Save/
    /// ClearCaptures 直通,不携带 caps),每字符步进零拷贝。返回匹配
    /// 终点(tape 索引);优先级截断语义与 pike_chars_capturing 同构
    /// (Match 后杀低优先级线程,高优先级线程继续贪心延伸)。
    fn pike_lazy_end(&self, tape: &RegexTape, start: usize) -> Option<usize> {
        let chars = &tape.chars[..];
        let n = chars.len();
        let vm = VmCtx {
            insns: &self.insns,
            chars,
            n,
            unicode: self.unicode,
        };
        let mut cvisited = take_visited(true, self.insns.len());
        let mut nvisited = take_visited(false, self.insns.len());
        let mut clist: Vec<usize> = Vec::new();
        let mut nlist: Vec<usize> = Vec::new();
        let mut accepted: Option<usize> = None;
        let mut initial_match = false;
        vm.add_lazy(0, &mut clist, &mut cvisited, start, &mut initial_match);
        if initial_match {
            accepted = Some(start);
        }
        for pos in start..n {
            let c = chars[pos];
            let mut next_match = false;
            for &pc in &clist {
                let target = match &self.insns[pc] {
                    Insn::Char(ch, ignore_case)
                        if char_eq(c, *ch, *ignore_case, self.unicode) =>
                    {
                        Some(pc + 1)
                    }
                    Insn::Class(ranges, neg, ignore_case, bitmap) => {
                        if class_insn_matches(
                            c,
                            ranges,
                            *neg,
                            *ignore_case,
                            *bitmap,
                            self.unicode,
                        ) {
                            Some(pc + 1)
                        } else {
                            None
                        }
                    }
                    Insn::Dot(dotall) if *dotall || !is_regex_line_terminator(c) => Some(pc + 1),
                    Insn::UnicodeProperty(ranges, negated, ignore_case, unicode_sets)
                        if unicode_property_matches(
                            c,
                            ranges,
                            *negated,
                            *ignore_case,
                            *unicode_sets,
                        ) =>
                    {
                        Some(pc + 1)
                    }
                    _ => None,
                };
                if let Some(t) = target {
                    vm.add_lazy(t, &mut nlist, &mut nvisited, pos + 1, &mut next_match);
                }
                if next_match {
                    break;
                }
            }
            if next_match {
                accepted = Some(pos + 1);
            }
            std::mem::swap(&mut clist, &mut nlist);
            nlist.clear();
            std::mem::swap(&mut cvisited, &mut nvisited);
            nvisited.fill(false);
            if clist.is_empty() {
                break;
            }
        }
        return_visited(cvisited, true);
        return_visited(nvisited, false);
        accepted
    }

    /// 懒捕获重放:从匹配起点用 CPS 回溯模拟器(与 lookaround/backref
    /// 路径共用)按 leftmost-greedy 优先序恢复完整捕获向量。端点由
    /// 调用方与 Pike 端点比对校验。
    fn replay_captures(&self, chars: &[RegexChar], start: usize) -> Option<Vec<Option<usize>>> {
        let num_slots = (self.num_groups + 1) * 2;
        let mut caps: Vec<Option<usize>> = vec![None; num_slots];
        let origin = start;
        let done = |p: usize, c: &mut Vec<Option<usize>>| -> Option<usize> {
            c[0] = Some(origin);
            c[1] = Some(p);
            Some(p)
        };
        self.match_at(&self.ast, chars, start, &mut caps, &done)
            .map(|_| caps)
    }

    /// Pike VM 快路径。阶段 6b(profile)分配优化:
    /// - `visited` 与 capture 缓冲从 thread-local 池复用(此前每次 exec 两个
    ///   `vec![false; n]` calloc + 每输入位置每线程一次 `caps.clone()` 堆分配
    ///   —— RegExp bench 的 malloc 风暴主源);匹配本身纯 Rust、无 JS 再入,
    ///   池借用跨 `run` 安全。
    /// - 输入 ASCII / 非 unicode JsString 时 byte_of/utf16_of 退化为恒等映射
    ///   (`None`),省两条 O(n) Vec。
    /// 全 caps Pike 老路径(懒捕获端点校验分歧时的回退,语义基准)。
    fn pike_chars_capturing(&self, tape: &RegexTape, start: usize, input: &str) -> Option<RegexMatch> {
        let chars = &tape.chars[..];
        let n = chars.len();
        let num_slots = (self.num_groups + 1) * 2;
        let vm = VmCtx {
            insns: &self.insns,
            chars,
            n,
            unicode: self.unicode,
        };

        let mut freelist = take_caps_freelist();
        let mut cvisited = take_visited(true, self.insns.len());
        let mut nvisited = take_visited(false, self.insns.len());
        let mut clist: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut nlist: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut accepted: Option<Vec<Option<usize>>> = None;
        let mut initial_match = None;

        let mut initial_caps = freelist.pop().unwrap_or_default();
        initial_caps.clear();
        initial_caps.resize(num_slots, None);
        vm.add(
            0,
            initial_caps,
            &mut clist,
            &mut cvisited,
            start,
            &mut initial_match,
            &mut freelist,
        );
        if initial_match.is_some() {
            accepted = initial_match;
        }

        for pos in start..n {
            let c = chars[pos];
            let mut next_match = None;
            for &(pc, ref caps) in &clist {
                // 从池里取缓冲做 caps 拷贝(替代每次 `caps.clone()` 的堆分配)。
                macro_rules! transition {
                    ($target:expr) => {{
                        let mut buf = freelist.pop().unwrap_or_default();
                        buf.clear();
                        buf.extend_from_slice(caps);
                        vm.add(
                            $target,
                            buf,
                            &mut nlist,
                            &mut nvisited,
                            pos + 1,
                            &mut next_match,
                            &mut freelist,
                        );
                    }};
                }
                match &self.insns[pc] {
                    Insn::Char(ch, ignore_case) => {
                        if char_eq(c, *ch, *ignore_case, self.unicode) {
                            transition!(pc + 1);
                        }
                    }
                    Insn::Class(ranges, neg, ignore_case, bitmap) => {
                        if class_insn_matches(
                            c,
                            ranges,
                            *neg,
                            *ignore_case,
                            *bitmap,
                            self.unicode,
                        ) {
                            transition!(pc + 1);
                        }
                    }
                    Insn::Dot(dotall) => {
                        if *dotall || !is_regex_line_terminator(c) {
                            transition!(pc + 1);
                        }
                    }
                    Insn::UnicodeProperty(ranges, negated, ignore_case, unicode_sets) => {
                        if unicode_property_matches(
                            c,
                            ranges,
                            *negated,
                            *ignore_case,
                            *unicode_sets,
                        ) {
                            transition!(pc + 1);
                        }
                    }
                    _ => {}
                }
                if next_match.is_some() {
                    break;
                }
            }
            if next_match.is_some() {
                accepted = next_match;
            }
            std::mem::swap(&mut clist, &mut nlist);
            // 回收死线程的 capture 缓冲(免掉下一轮的堆分配)。
            for (_, dead) in nlist.drain(..) {
                freelist.push(dead);
            }
            std::mem::swap(&mut cvisited, &mut nvisited);
            nvisited.fill(false);
            if clist.is_empty() {
                break;
            }
        }

        let result = accepted.map(|caps| build_match(input, tape, &caps));
        return_visited(cvisited, true);
        return_visited(nvisited, false);
        // 剩余缓冲与活线程的缓冲都回池(上限截断防膨胀)。
        for (_, live) in clist.drain(..) {
            freelist.push(live);
        }
        return_caps_freelist(freelist);
        result
    }

    // ---- Backtracking simulator (lookaround + backrefs) --------------------

    fn run_backtrack(&self, input: &str, tape: &RegexTape, start: usize) -> Option<RegexMatch> {
        let chars = &tape.chars[..];
        let num_slots = (self.num_groups + 1) * 2;
        for s in start..=chars.len() {
            let mut caps: Vec<Option<usize>> = vec![None; num_slots];
            let origin = s;
            // The top continuation records group 0 (whole match) and accepts.
            let done = |p: usize, c: &mut Vec<Option<usize>>| -> Option<usize> {
                c[0] = Some(origin);
                c[1] = Some(p);
                Some(p)
            };
            if let Some(_) = self.match_at(&self.ast, chars, s, &mut caps, &done) {
                return Some(build_match(input, tape, &caps));
            }
        }
        None
    }

    /// Continuation-passing backtracking matcher over the AST.
    ///
    /// `cont(end_pos, caps)` represents "the rest of the pattern still to
    /// match" — on a successful overall match it returns `Some(final_pos)`.
    /// Each node tries every way it can match and, for each, hands control to
    /// `cont`. Capture state is mutated in place and restored (via cheap clone
    /// of the small caps vector) when a branch is abandoned.
    fn match_at(
        &self,
        node: &Ast,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        match node {
            Ast::Empty => cont(pos, caps),
            Ast::Char(c, ignore_case) => {
                if pos < chars.len() && char_eq(chars[pos], *c, *ignore_case, self.unicode) {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::Dot(dotall) => {
                if pos < chars.len() && (*dotall || !is_regex_line_terminator(chars[pos])) {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::Class(r, neg, ignore_case) => {
                if pos < chars.len()
                    && class_matches(chars[pos], r, *neg, *ignore_case, self.unicode)
                {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::Start(multiline) => {
                if pos == 0 || (*multiline && pos > 0 && chars[pos - 1].is('\n')) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::End(multiline) => {
                if pos == chars.len() || (*multiline && pos < chars.len() && chars[pos].is('\n')) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::WordBoundary(ignore_case) => {
                if is_boundary(chars, pos, *ignore_case, self.unicode) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::NotWordBoundary(ignore_case) => {
                if !is_boundary(chars, pos, *ignore_case, self.unicode) {
                    cont(pos, caps)
                } else {
                    None
                }
            }
            Ast::UnicodeProperty(ranges, negated, ignore_case, unicode_sets) => {
                if pos < chars.len()
                    && unicode_property_matches(
                        chars[pos],
                        ranges,
                        *negated,
                        *ignore_case,
                        *unicode_sets,
                    )
                {
                    cont(pos + 1, caps)
                } else {
                    None
                }
            }
            Ast::UnicodeSet(set, ignore_case) => {
                for string in &set.strings {
                    if pos + string.len() <= chars.len()
                        && string.iter().enumerate().all(|(offset, expected)| {
                            unicode_set_code_point_eq(chars[pos + offset], *expected, *ignore_case)
                        })
                    {
                        if let Some(result) = cont(pos + string.len(), caps) {
                            return Some(result);
                        }
                    }
                }
                if pos < chars.len()
                    && class_matches(chars[pos], &set.ranges, false, *ignore_case, self.unicode)
                {
                    if let Some(result) = cont(pos + 1, caps) {
                        return Some(result);
                    }
                }
                None
            }
            Ast::Concat(parts) => self.m_concat(parts, 0, chars, pos, caps, cont),
            Ast::Alt(alts) => {
                for a in alts {
                    let saved = caps.clone();
                    if let Some(p) = self.match_at(a, chars, pos, caps, cont) {
                        return Some(p);
                    }
                    *caps = saved;
                }
                None
            }
            Ast::Star(body, greedy) => self.m_star(body, *greedy, chars, pos, caps, cont),
            Ast::Plus(body, greedy) => {
                // One required copy, then a star — guard against empty matches.
                self.match_at(body, chars, pos, caps, &|p, c| {
                    if p > pos {
                        self.m_star(body, *greedy, chars, p, c, cont)
                    } else {
                        cont(p, c)
                    }
                })
            }
            Ast::Quest(body, greedy) => {
                let saved = caps.clone();
                if *greedy && !is_always_zero_width(body) {
                    if let Some(p) = self.match_at(body, chars, pos, caps, cont) {
                        return Some(p);
                    }
                    *caps = saved;
                    cont(pos, caps)
                } else {
                    if let Some(p) = cont(pos, caps) {
                        return Some(p);
                    }
                    *caps = saved;
                    self.match_at(body, chars, pos, caps, cont)
                }
            }
            Ast::Repeat(body, min, max, greedy) => {
                let body_width = min_match_width(body);
                if body_width > 0 && *min > chars.len().saturating_sub(pos) / body_width {
                    return None;
                }
                self.m_repeat(body, *min, *max, *greedy, chars, pos, caps, cont)
            }
            Ast::Group(inner, n) => {
                let slot = 2 * n;
                let save_start = caps.get(slot).copied().flatten();
                if slot < caps.len() {
                    caps[slot] = Some(pos);
                }
                let result = self.match_at(inner, chars, pos, caps, &|p, c| {
                    let save_end = c.get(slot + 1).copied().flatten();
                    if slot + 1 < c.len() {
                        c[slot + 1] = Some(p);
                    }
                    match cont(p, c) {
                        Some(r) => Some(r),
                        None => {
                            if slot + 1 < c.len() {
                                c[slot + 1] = save_end;
                            }
                            None
                        }
                    }
                });
                if result.is_none() && slot < caps.len() {
                    caps[slot] = save_start;
                }
                result
            }
            Ast::ResetCaptures(inner, groups) => {
                let saved: Vec<_> = groups
                    .iter()
                    .map(|group| {
                        let slot = 2 * group;
                        (
                            slot,
                            caps.get(slot).copied().flatten(),
                            caps.get(slot + 1).copied().flatten(),
                        )
                    })
                    .collect();
                for (slot, _, _) in &saved {
                    if *slot + 1 < caps.len() {
                        caps[*slot] = None;
                        caps[*slot + 1] = None;
                    }
                }
                let result = self.match_at(inner, chars, pos, caps, cont);
                if result.is_none() {
                    for (slot, start, end) in saved {
                        if slot + 1 < caps.len() {
                            caps[slot] = start;
                            caps[slot + 1] = end;
                        }
                    }
                }
                result
            }
            Ast::Look(inner, ahead, positive) => {
                self.m_look(inner, *ahead, *positive, chars, pos, caps, cont)
            }
            Ast::Backref(numbers, ignore_case) => {
                let capture = numbers.iter().find_map(|number| {
                    let slot = 2 * number;
                    Some((
                        caps.get(slot).copied().flatten()?,
                        caps.get(slot + 1).copied().flatten()?,
                    ))
                });
                match capture {
                    Some((s, e)) => {
                        let glen = e - s;
                        if pos + glen <= chars.len()
                            && chars[pos..pos + glen]
                                .iter()
                                .zip(&chars[s..e])
                                .all(|(a, b)| regex_char_eq(*a, *b, *ignore_case, self.unicode))
                        {
                            cont(pos + glen, caps)
                        } else {
                            None
                        }
                    }
                    None => {
                        // Unmatched group: a backreference matches the empty string.
                        cont(pos, caps)
                    }
                }
            }
            Ast::NamedBackref(..) => {
                unreachable!("named backreferences are resolved after parsing")
            }
        }
    }

    fn m_concat(
        &self,
        parts: &[Ast],
        i: usize,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if i == parts.len() {
            return cont(pos, caps);
        }
        self.match_at(&parts[i], chars, pos, caps, &|p, c| {
            self.m_concat(parts, i + 1, chars, p, c, cont)
        })
    }

    /// Greedy/lazy Kleene star with empty-match loop protection: a further
    /// iteration is only attempted when it advanced the position.
    fn m_star(
        &self,
        body: &Ast,
        greedy: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if greedy {
            let saved = caps.clone();
            let more = self.match_at(body, chars, pos, caps, &|p, c| {
                if p > pos {
                    self.m_star(body, true, chars, p, c, cont)
                } else {
                    None
                }
            });
            if more.is_some() {
                return more;
            }
            *caps = saved;
            cont(pos, caps)
        } else {
            let saved = caps.clone();
            if let Some(p) = cont(pos, caps) {
                return Some(p);
            }
            *caps = saved;
            self.match_at(body, chars, pos, caps, &|p, c| {
                if p > pos {
                    self.m_star(body, false, chars, p, c, cont)
                } else {
                    None
                }
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn m_repeat(
        &self,
        body: &Ast,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if is_always_zero_width(body) {
            if min == 0 && max == Some(0) {
                return cont(pos, caps);
            }
            return self.match_at(body, chars, pos, caps, cont);
        }
        self.m_repeat_from(body, 0, min, max, greedy, chars, pos, caps, cont)
    }

    #[allow(clippy::too_many_arguments)]
    fn m_repeat_from(
        &self,
        body: &Ast,
        count: usize,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        if count < min {
            return self.match_at(body, chars, pos, caps, &|next, next_caps| {
                if next == pos && count + 1 < min {
                    return None;
                }
                self.m_repeat_from(
                    body,
                    count + 1,
                    min,
                    max,
                    greedy,
                    chars,
                    next,
                    next_caps,
                    cont,
                )
            });
        }

        let can_repeat = max.map_or(true, |limit| count < limit);
        let saved = caps.clone();
        if greedy && can_repeat {
            if let Some(result) = self.match_at(body, chars, pos, caps, &|next, next_caps| {
                if next == pos {
                    return None;
                }
                self.m_repeat_from(
                    body,
                    count + 1,
                    min,
                    max,
                    true,
                    chars,
                    next,
                    next_caps,
                    cont,
                )
            }) {
                return Some(result);
            }
            *caps = saved.clone();
        }

        if let Some(result) = cont(pos, caps) {
            return Some(result);
        }

        *caps = saved;
        if !greedy && can_repeat {
            return self.match_at(body, chars, pos, caps, &|next, next_caps| {
                if next == pos {
                    return None;
                }
                self.m_repeat_from(
                    body,
                    count + 1,
                    min,
                    max,
                    false,
                    chars,
                    next,
                    next_caps,
                    cont,
                )
            });
        }
        None
    }

    fn m_look(
        &self,
        inner: &Ast,
        ahead: bool,
        positive: bool,
        chars: &[RegexChar],
        pos: usize,
        caps: &mut Vec<Option<usize>>,
        cont: &dyn Fn(usize, &mut Vec<Option<usize>>) -> Option<usize>,
    ) -> Option<usize> {
        // Sub-match continuation: succeed and report the position reached. The
        // end position is what lookbehind compares against `pos`.
        let accept = |p: usize, _: &mut Vec<Option<usize>>| Some(p);

        if ahead {
            let saved = caps.clone();
            let matched = self.match_at(inner, chars, pos, caps, &accept);
            if positive {
                // Positive lookahead: inner must match; its captures are kept.
                if matched.is_some() {
                    cont(pos, caps)
                } else {
                    *caps = saved;
                    None
                }
            } else {
                // Negative lookahead: inner must NOT match; discard its captures.
                *caps = saved;
                if matched.is_none() {
                    cont(pos, caps)
                } else {
                    None
                }
            }
        } else {
            // Lookbehind evaluates its Pattern in reverse matching direction.
            // Run a structurally reversed AST over the complete reversed input,
            // then translate captures back to forward input coordinates.
            let reversed_chars: Vec<RegexChar> = chars.iter().rev().copied().collect();
            let reversed_pos = chars.len() - pos;
            let reversed_inner = reverse_for_lookbehind(inner);
            let mut lookbehind_groups = Vec::new();
            collect_group_numbers(inner, &mut lookbehind_groups);
            let mut trial = caps.clone();
            for pair in trial.chunks_mut(2) {
                let start = pair[0];
                let end = pair.get(1).copied().flatten();
                pair[0] = end
                    .filter(|end| *end <= chars.len())
                    .map(|end| chars.len() - end);
                if pair.len() > 1 {
                    pair[1] = start
                        .filter(|start| *start <= chars.len())
                        .map(|start| chars.len() - start);
                }
            }
            let matched = self.match_at(
                &reversed_inner,
                &reversed_chars,
                reversed_pos,
                &mut trial,
                &accept,
            );
            if positive {
                if matched.is_some() {
                    for group in lookbehind_groups {
                        let slot = 2 * group;
                        if slot + 1 < caps.len() && slot + 1 < trial.len() {
                            caps[slot] = trial[slot + 1].map(|end| chars.len() - end);
                            caps[slot + 1] = trial[slot].map(|start| chars.len() - start);
                        }
                    }
                    cont(pos, caps)
                } else {
                    None
                }
            } else {
                if matched.is_none() {
                    cont(pos, caps)
                } else {
                    None
                }
            }
        }
    }
}

fn reverse_for_lookbehind(ast: &Ast) -> Ast {
    match ast {
        Ast::Concat(nodes) => Ast::Concat(nodes.iter().rev().map(reverse_for_lookbehind).collect()),
        Ast::Alt(nodes) => Ast::Alt(nodes.iter().map(reverse_for_lookbehind).collect()),
        Ast::Star(node, greedy) => Ast::Star(Box::new(reverse_for_lookbehind(node)), *greedy),
        Ast::Plus(node, greedy) => Ast::Plus(Box::new(reverse_for_lookbehind(node)), *greedy),
        Ast::Quest(node, greedy) => Ast::Quest(Box::new(reverse_for_lookbehind(node)), *greedy),
        Ast::Repeat(node, min, max, greedy) => {
            Ast::Repeat(Box::new(reverse_for_lookbehind(node)), *min, *max, *greedy)
        }
        Ast::ResetCaptures(node, groups) => {
            Ast::ResetCaptures(Box::new(reverse_for_lookbehind(node)), groups.clone())
        }
        Ast::Group(node, group) => Ast::Group(Box::new(reverse_for_lookbehind(node)), *group),
        Ast::Start(multiline) => Ast::End(*multiline),
        Ast::End(multiline) => Ast::Start(*multiline),
        Ast::Look(node, ahead, positive) => {
            Ast::Look(Box::new(reverse_for_lookbehind(node)), !*ahead, *positive)
        }
        other => other.clone(),
    }
}

/// Convert a char-offset capture vector into a byte-offset `RegexMatch`.
/// 偏移表为 `None`(恒等映射)时索引即偏移,无需查表。
fn build_match(input: &str, tape: &RegexTape, caps: &[Option<usize>]) -> RegexMatch {
    let byte_end = tape
        .byte_of
        .as_ref()
        .and_then(|v| v.last().copied())
        .unwrap_or(input.len());
    let utf16_end = tape
        .utf16_of
        .as_ref()
        .and_then(|v| v.last().copied())
        .unwrap_or(tape.chars.len());
    let captures_for = |identity: bool, offsets: Option<&Vec<usize>>, end: usize| {
        caps.chunks(2)
            .map(|chunk| match (chunk[0], chunk[1]) {
                (Some(s), Some(e)) => Some((
                    if identity {
                        s.min(end)
                    } else {
                        offsets.and_then(|v| v.get(s)).copied().unwrap_or(end)
                    },
                    if identity {
                        e.min(end)
                    } else {
                        offsets.and_then(|v| v.get(e)).copied().unwrap_or(end)
                    },
                )),
                _ => None,
            })
            .collect()
    };
    RegexMatch {
        captures: captures_for(tape.byte_of.is_none(), tape.byte_of.as_ref(), byte_end),
        captures_utf16: captures_for(
            tape.utf16_of.is_none(),
            tape.utf16_of.as_ref(),
            utf16_end,
        ),
    }
}

// ---- Pike VM thread runner (follows non-consuming instructions) -----------

/// Pike VM 的跨 exec 暂存池:capture 缓冲与 visited 位图。匹配是纯 Rust
/// (不跑 JS、无再入),借用跨单次匹配安全;池跨 exec 复用以消掉每次
/// exec 的 calloc/free 风暴(RegExp bench 画像:malloc 家族 35%+)。
thread_local! {
    static CAPS_FREELIST: std::cell::RefCell<Vec<Vec<Option<usize>>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static VISITED_A: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
    static VISITED_B: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 池中最多保留的 capture 缓冲数(防无界膨胀)。
const CAPS_POOL_CAP: usize = 4096;

fn take_caps_freelist() -> Vec<Vec<Option<usize>>> {
    CAPS_FREELIST.with(|pool| std::mem::take(&mut *pool.borrow_mut()))
}

fn return_caps_freelist(mut pool: Vec<Vec<Option<usize>>>) {
    pool.truncate(CAPS_POOL_CAP);
    CAPS_FREELIST.with(|slot| *slot.borrow_mut() = pool);
}

fn take_visited(which: bool, len: usize) -> Vec<bool> {
    let cell = if which { &VISITED_A } else { &VISITED_B };
    cell.with(|slot| {
        let mut buf = std::mem::take(&mut *slot.borrow_mut());
        buf.resize(len, false);
        buf.fill(false);
        buf
    })
}

fn return_visited(buf: Vec<bool>, which: bool) {
    let cell = if which { &VISITED_A } else { &VISITED_B };
    cell.with(|slot| *slot.borrow_mut() = buf);
}

struct VmCtx<'a> {
    insns: &'a [Insn],
    chars: &'a [RegexChar],
    n: usize,
    unicode: bool,
}

impl<'a> VmCtx<'a> {
    /// 无捕获线程的 epsilon 展开(懒捕获主循环用):Save/ClearCaptures
    /// 直通(捕获延迟到重放),Split 的 a 分支递归、b 分支转循环免栈。
    fn add_lazy(
        &self,
        mut pc: usize,
        list: &mut Vec<usize>,
        visited: &mut [bool],
        pos: usize,
        matched: &mut bool,
    ) {
        loop {
            if *matched || pc >= self.insns.len() || visited[pc] {
                return;
            }
            visited[pc] = true;
            match &self.insns[pc] {
                Insn::Jmp(x) => pc = *x,
                Insn::Split(a, b) => {
                    self.add_lazy(*a, list, visited, pos, matched);
                    pc = *b;
                }
                Insn::Save(_) | Insn::ClearCaptures(_) => pc += 1,
                Insn::Match => {
                    *matched = true;
                    return;
                }
                Insn::Start(multiline) => {
                    if pos == 0 || (*multiline && pos > 0 && self.chars[pos - 1].is('\n')) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::End(multiline) => {
                    if pos == self.n
                        || (*multiline && pos < self.n && self.chars[pos].is('\n'))
                    {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::WordB(ignore_case) => {
                    if is_boundary(self.chars, pos, *ignore_case, self.unicode) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::NotWordB(ignore_case) => {
                    if !is_boundary(self.chars, pos, *ignore_case, self.unicode) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                _ => {
                    list.push(pc);
                    return;
                }
            }
        }
    }

    fn add(
        &self,
        mut pc: usize,
        mut caps: Vec<Option<usize>>,
        list: &mut Vec<(usize, Vec<Option<usize>>)>,
        visited: &mut [bool],
        pos: usize,
        matched: &mut Option<Vec<Option<usize>>>,
        freelist: &mut Vec<Vec<Option<usize>>>,
    ) {
        loop {
            if matched.is_some() || pc >= self.insns.len() || visited[pc] {
                break;
            }
            visited[pc] = true;
            match &self.insns[pc] {
                Insn::Jmp(x) => {
                    pc = *x;
                }
                Insn::Split(a, b) => {
                    let mut caps_b = freelist.pop().unwrap_or_default();
                    caps_b.clear();
                    caps_b.extend_from_slice(&caps);
                    self.add(*a, caps, list, visited, pos, matched, freelist);
                    self.add(*b, caps_b, list, visited, pos, matched, freelist);
                    return;
                }
                Insn::Save(slot) => {
                    if *slot < caps.len() {
                        caps[*slot] = Some(pos);
                    }
                    pc += 1;
                }
                Insn::ClearCaptures(groups) => {
                    for group in groups {
                        let slot = 2 * group;
                        if slot + 1 < caps.len() {
                            caps[slot] = None;
                            caps[slot + 1] = None;
                        }
                    }
                    pc += 1;
                }
                Insn::Match => {
                    *matched = Some(caps.clone());
                    return;
                }
                Insn::Start(multiline) => {
                    if pos == 0 || (*multiline && pos > 0 && self.chars[pos - 1].is('\n')) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::End(multiline) => {
                    if pos == self.n || (*multiline && pos < self.n && self.chars[pos].is('\n')) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::WordB(ignore_case) => {
                    if is_boundary(self.chars, pos, *ignore_case, self.unicode) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                Insn::NotWordB(ignore_case) => {
                    if !is_boundary(self.chars, pos, *ignore_case, self.unicode) {
                        pc += 1;
                    } else {
                        return;
                    }
                }
                _ => {
                    list.push((pc, caps));
                    return;
                }
            }
        }
    }
}

// ---- Shared helpers -------------------------------------------------------

fn is_boundary(chars: &[RegexChar], pos: usize, ignore_case: bool, unicode: bool) -> bool {
    let prev = pos > 0 && is_word_char(chars[pos - 1], ignore_case, unicode);
    let curr = pos < chars.len() && is_word_char(chars[pos], ignore_case, unicode);
    prev != curr
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegexChar {
    Scalar(char),
    Surrogate(u16),
}

const PATTERN_SURROGATE_BASE: u32 = 0xF0000;

pub(super) fn code_unit_tape_char(unit: u16) -> char {
    if (0xd800..=0xdfff).contains(&unit) {
        char::from_u32(PATTERN_SURROGATE_BASE + u32::from(unit)).unwrap()
    } else {
        char::from_u32(u32::from(unit)).unwrap()
    }
}

pub(super) fn tape_surrogate_unit(character: char) -> Option<u16> {
    let value = character as u32;
    (PATTERN_SURROGATE_BASE + 0xd800..=PATTERN_SURROGATE_BASE + 0xdfff)
        .contains(&value)
        .then(|| (value - PATTERN_SURROGATE_BASE) as u16)
}

impl RegexChar {
    fn code_point(self) -> u32 {
        match self {
            Self::Scalar(character) => character as u32,
            Self::Surrogate(unit) => u32::from(unit),
        }
    }

    fn is(self, character: char) -> bool {
        matches!(self, Self::Scalar(candidate) if candidate == character)
    }
}

/// 输入的解码 tape。`byte_of`/`utf16_of` 为 `None` 时是恒等映射
/// (tape 索引即偏移)—— 输入 ASCII(&str 路径)或非 unicode(JsString
/// 路径,code-unit 索引本来就是两种偏移)时成立,省两条 O(n) Vec。
struct RegexTape {
    chars: Vec<RegexChar>,
    byte_of: Option<Vec<usize>>,
    utf16_of: Option<Vec<usize>>,
}

impl RegexTape {
    fn byte_at(&self, index: usize) -> usize {
        self.byte_of.as_ref().map_or(index, |v| v[index])
    }

    /// 第一个 tape 索引,其 UTF-16 偏移 >= `start`(恒等时即 min(start, len))。
    fn start_index_utf16(&self, start: usize) -> usize {
        match &self.utf16_of {
            None => start.min(self.chars.len()),
            Some(offsets) => tape_index_for_offset(offsets, start),
        }
    }

    /// 第一个 tape 索引,其字节偏移 >= `start`(恒等时即 min(start, len))。
    fn start_index_byte(&self, start: usize) -> usize {
        match &self.byte_of {
            None => start.min(self.chars.len()),
            Some(offsets) => tape_index_for_offset(offsets, start),
        }
    }
}

fn regex_tape(input: &str, unicode: bool) -> RegexTape {
    // ASCII 输入:字符/字节/UTF-16 单位一一对应,两表恒等,全部省略。
    if input.is_ascii() {
        let chars = input.chars().map(RegexChar::Scalar).collect();
        return RegexTape {
            chars,
            byte_of: None,
            utf16_of: None,
        };
    }
    if unicode {
        let mut chars = Vec::new();
        let mut byte_of = Vec::new();
        let mut utf16_of = Vec::new();
        let mut utf16 = 0;
        for (byte, character) in input.char_indices() {
            byte_of.push(byte);
            utf16_of.push(utf16);
            chars.push(RegexChar::Scalar(character));
            utf16 += character.len_utf16();
        }
        byte_of.push(input.len());
        utf16_of.push(utf16);
        return RegexTape {
            chars,
            byte_of: Some(byte_of),
            utf16_of: Some(utf16_of),
        };
    }

    let mut chars = Vec::new();
    let mut byte_of = Vec::new();
    let mut utf16_of = Vec::new();
    let mut utf16 = 0;
    for (byte, character) in input.char_indices() {
        let mut units = [0u16; 2];
        let encoded = character.encode_utf16(&mut units);
        for (index, unit) in encoded.iter().enumerate() {
            let _ = index;
            byte_of.push(byte);
            utf16_of.push(utf16);
            chars.push(regex_char_from_code_unit(*unit));
            utf16 += 1;
        }
    }
    byte_of.push(input.len());
    utf16_of.push(utf16);
    RegexTape {
        chars,
        byte_of: Some(byte_of),
        utf16_of: Some(utf16_of),
    }
}

fn regex_tape_js_string(input: &JsString, unicode: bool) -> RegexTape {
    // 非 unicode:每 code unit 一个 tape 元素,两种偏移都恒等于索引。
    if !unicode {
        let chars = input
            .code_units()
            .iter()
            .map(|&unit| regex_char_from_code_unit(unit))
            .collect();
        return RegexTape {
            chars,
            byte_of: None,
            utf16_of: None,
        };
    }
    let mut chars = Vec::new();
    let mut byte_of = Vec::new();
    let mut utf16_of = Vec::new();
    let mut index = 0;
    while index < input.len() {
        byte_of.push(index);
        utf16_of.push(index);
        let unit = input.code_units()[index];
        if (0xd800..=0xdbff).contains(&unit)
            && input
                .code_units()
                .get(index + 1)
                .is_some_and(|trail| (0xdc00..=0xdfff).contains(trail))
        {
            let trail = input.code_units()[index + 1];
            let scalar = 0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(trail) - 0xdc00);
            chars.push(RegexChar::Scalar(
                char::from_u32(scalar).expect("valid surrogate pair"),
            ));
            index += 2;
        } else {
            chars.push(regex_char_from_code_unit(unit));
            index += 1;
        }
    }
    byte_of.push(input.len());
    utf16_of.push(input.len());
    RegexTape {
        chars,
        byte_of: Some(byte_of),
        utf16_of: Some(utf16_of),
    }
}

fn regex_char_from_code_unit(unit: u16) -> RegexChar {
    if (0xD800..=0xDFFF).contains(&unit) {
        RegexChar::Surrogate(unit)
    } else {
        RegexChar::Scalar(char::from_u32(u32::from(unit)).unwrap())
    }
}

fn tape_index_for_offset(offsets: &[usize], offset: usize) -> usize {
    offsets
        .iter()
        .position(|candidate| *candidate >= offset)
        .unwrap_or_else(|| offsets.len().saturating_sub(1))
}

fn is_regex_line_terminator(c: RegexChar) -> bool {
    matches!(c, RegexChar::Scalar('\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn is_word_char(c: RegexChar, ignore_case: bool, unicode: bool) -> bool {
    let RegexChar::Scalar(c) = c else {
        return false;
    };
    c.is_ascii_alphanumeric()
        || c == '_'
        || (ignore_case && unicode && matches!(c, '\u{017f}' | '\u{212a}'))
}

fn unicode_property_matches(
    c: RegexChar,
    ranges: &[(u32, u32)],
    negated: bool,
    ignore_case: bool,
    unicode_sets: bool,
) -> bool {
    // Unicode property tables are sorted, disjoint ranges. Binary lookup is
    // essential for generated Test262 cases that match hundreds of thousands
    // of code points against properties containing thousands of ranges.
    let base_matches = |candidate: u32| {
        let index = ranges.partition_point(|(_, end)| *end < candidate);
        ranges
            .get(index)
            .is_some_and(|(start, end)| *start <= candidate && candidate <= *end)
    };
    let case_closed_match = if ignore_case {
        match c {
            RegexChar::Scalar(c) => {
                base_matches(c as u32)
                    || c.to_lowercase()
                        .any(|candidate| base_matches(candidate as u32))
                    || c.to_uppercase()
                        .any(|candidate| base_matches(candidate as u32))
            }
            RegexChar::Surrogate(unit) => base_matches(u32::from(unit)),
        }
    } else {
        base_matches(c.code_point())
    };
    if negated && ignore_case && !unicode_sets {
        match c {
            RegexChar::Scalar(character) => {
                !base_matches(character as u32)
                    || character
                        .to_lowercase()
                        .any(|candidate| !base_matches(candidate as u32))
                    || character
                        .to_uppercase()
                        .any(|candidate| !base_matches(candidate as u32))
            }
            RegexChar::Surrogate(unit) => !base_matches(u32::from(unit)),
        }
    } else {
        case_closed_match != negated
    }
}

pub(super) fn unicode_property_ranges(property: &str) -> Option<Vec<(u32, u32)>> {
    use regex_syntax::hir::{Class, HirKind};

    fn parse_property(property: &str) -> Option<regex_syntax::hir::Hir> {
        let pattern = format!(r"\p{{{property}}}");
        regex_syntax::ParserBuilder::new()
            .unicode(true)
            .build()
            .parse(&pattern)
            .ok()
    }

    if let Some((name, value)) = property.split_once('=') {
        if matches!(name, "Script" | "sc") {
            return icu_script_ranges(value, false);
        }
        if matches!(name, "Script_Extensions" | "scx") {
            return icu_script_ranges(value, true);
        }
        if matches!(name, "General_Category" | "gc") {
            return icu_general_category_ranges(value);
        }
        return None;
    }

    if property == "Any" {
        return Some(vec![(0, 0x10ffff)]);
    }
    if property == "ASCII" {
        return Some(vec![(0, 0x7f)]);
    }
    if property == "Assigned" {
        return icu_general_category_ranges("Unassigned")
            .map(|ranges| complement_code_point_ranges(&ranges));
    }
    let binary_property = match property {
        "IDSB" | "IDS_Binary_Operator" => "Ids_Binary_Operator",
        "IDST" | "IDS_Trinary_Operator" => "Ids_Trinary_Operator",
        "IDC" | "ID_Continue" => "Id_Continue",
        "IDS" | "ID_Start" => "Id_Start",
        _ => property,
    };
    if let Some(set) = icu_properties::CodePointSetData::new_for_ecma262(binary_property.as_bytes())
    {
        return Some(
            set.iter_ranges()
                .map(|range| (*range.start(), *range.end()))
                .collect(),
        );
    }
    if let Some(ranges) = icu_general_category_ranges(property) {
        return Some(ranges);
    }

    let hir = parse_property(property)?;
    let HirKind::Class(Class::Unicode(class)) = hir.kind() else {
        return None;
    };
    Some(
        class
            .iter()
            .map(|range| (range.start() as u32, range.end() as u32))
            .collect(),
    )
}

fn icu_general_category_ranges(value: &str) -> Option<Vec<(u32, u32)>> {
    use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
    use icu_properties::{CodePointMapData, PropertyParser};

    let map = CodePointMapData::<GeneralCategory>::new();
    let group = match value {
        "C" | "Other" => Some(GeneralCategoryGroup::Other),
        "LC" | "Cased_Letter" => Some(GeneralCategoryGroup::CasedLetter),
        "L" | "Letter" => Some(GeneralCategoryGroup::Letter),
        "M" | "Mark" | "Combining_Mark" => Some(GeneralCategoryGroup::Mark),
        "N" | "Number" => Some(GeneralCategoryGroup::Number),
        "P" | "Punctuation" | "punct" => Some(GeneralCategoryGroup::Punctuation),
        "S" | "Symbol" => Some(GeneralCategoryGroup::Symbol),
        "Z" | "Separator" => Some(GeneralCategoryGroup::Separator),
        _ => None,
    };
    let ranges: Box<dyn Iterator<Item = std::ops::RangeInclusive<u32>>> = if let Some(group) = group
    {
        Box::new(map.iter_ranges_for_group(group))
    } else {
        let category = PropertyParser::<GeneralCategory>::new().get_strict(value)?;
        Box::new(map.iter_ranges_for_value(category))
    };
    Some(ranges.map(|range| (*range.start(), *range.end())).collect())
}

fn icu_script_ranges(value: &str, extensions: bool) -> Option<Vec<(u32, u32)>> {
    use icu_properties::props::Script;
    use icu_properties::script::ScriptWithExtensions;
    use icu_properties::{CodePointMapData, PropertyParser};

    let script = PropertyParser::<Script>::new().get_strict(value)?;
    let ranges: Box<dyn Iterator<Item = std::ops::RangeInclusive<u32>>> = if extensions {
        Box::new(ScriptWithExtensions::new().get_script_extensions_ranges(script))
    } else {
        Box::new(CodePointMapData::<Script>::new().iter_ranges_for_value(script))
    };
    Some(ranges.map(|range| (*range.start(), *range.end())).collect())
}

pub(super) fn pattern_code_point(character: char) -> u32 {
    tape_surrogate_unit(character).map_or(character as u32, u32::from)
}

pub(super) fn is_reserved_double_punctuator(character: char) -> bool {
    matches!(
        character,
        '&' | '!'
            | '#'
            | '$'
            | '%'
            | '*'
            | '+'
            | ','
            | '.'
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '^'
            | '`'
            | '~'
    )
}

pub(super) fn is_unicode_set_syntax_character(character: char) -> bool {
    matches!(
        character,
        '(' | ')' | '[' | ']' | '{' | '}' | '/' | '-' | '\\' | '|'
    ) || is_reserved_double_punctuator(character)
}

pub(super) fn is_unicode_atom_identity_escape(character: char) -> bool {
    matches!(
        character,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/'
    )
}

pub(super) fn is_unicode_class_identity_escape(character: char) -> bool {
    is_unicode_atom_identity_escape(character) || character == '-'
}

fn unicode_set_code_point_eq(actual: RegexChar, expected: u32, ignore_case: bool) -> bool {
    if actual.code_point() == expected {
        return true;
    }
    let (RegexChar::Scalar(actual), Some(expected)) = (actual, char::from_u32(expected)) else {
        return false;
    };
    ignore_case && unicode_case_equivalent(actual, expected)
}

pub(super) fn unicode_string_property(_property: &str) -> Option<Vec<Vec<u32>>> {
    super::properties::get(_property)
        .map(|strings| strings.iter().map(|string| string.to_vec()).collect())
}

fn char_eq(a: RegexChar, b: char, ignore_case: bool, unicode: bool) -> bool {
    if a.code_point() == pattern_code_point(b) {
        return true;
    }
    let RegexChar::Scalar(a) = a else {
        return false;
    };
    if tape_surrogate_unit(b).is_some() {
        return false;
    }
    ignore_case
        && if unicode {
            unicode_case_equivalent(a, b)
        } else {
            a.to_ascii_lowercase() == b.to_ascii_lowercase()
        }
}

fn regex_char_eq(a: RegexChar, b: RegexChar, ignore_case: bool, unicode: bool) -> bool {
    match b {
        RegexChar::Scalar(b) => char_eq(a, b, ignore_case, unicode),
        RegexChar::Surrogate(b) => a == RegexChar::Surrogate(b),
    }
}

/// `Insn::Class` 的位图快路径:ASCII 输入 O(1) 位查(编译期预计算),
/// 非 ASCII / lone surrogate / unicode case 变体回退 `class_matches`
/// 全语义。ASCII 的 ignore_case 即字母位互换(与 ASCII 的
/// to_ascii_upper/lower 语义一致)。
#[inline]
fn class_insn_matches(
    c: RegexChar,
    ranges: &[(u32, u32)],
    negated: bool,
    ignore_case: bool,
    bitmap: u128,
    unicode: bool,
) -> bool {
    if let RegexChar::Scalar(ch) = c {
        let cp = ch as u32;
        if cp < 128 {
            let mut hit = bitmap & (1u128 << cp) != 0;
            if !hit && ignore_case && ch.is_ascii_alphabetic() {
                hit = bitmap & (1u128 << (cp ^ 0x20)) != 0;
            }
            return hit != negated;
        }
    }
    class_matches(c, ranges, negated, ignore_case, unicode)
}

fn class_matches(
    c: RegexChar,
    ranges: &[(u32, u32)],
    negated: bool,
    ignore_case: bool,
    unicode: bool,
) -> bool {
    let code_point = c.code_point();
    let mut found = false;
    for &(lo, hi) in ranges {
        if code_point >= lo && code_point <= hi {
            found = true;
            break;
        }
        if ignore_case {
            if let RegexChar::Scalar(c) = c {
                let cl = if unicode {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    c.to_ascii_lowercase()
                };
                let cu = if unicode {
                    c.to_uppercase().next().unwrap_or(c)
                } else {
                    c.to_ascii_uppercase()
                };
                if ((cl as u32) >= lo && (cl as u32) <= hi)
                    || ((cu as u32) >= lo && (cu as u32) <= hi)
                    || (unicode
                        && lo == hi
                        && char::from_u32(lo)
                            .is_some_and(|target| unicode_case_equivalent(c, target)))
                {
                    found = true;
                    break;
                }
            }
        }
    }
    found != negated
}

fn unicode_case_equivalent(left: char, right: char) -> bool {
    left == right
        || left.to_lowercase().eq(right.to_lowercase())
        || left.to_uppercase().eq(right.to_uppercase())
}

pub(super) fn regexp_whitespace_ranges() -> Vec<(u32, u32)> {
    vec![
        (0x0009, 0x000d),
        (0x0020, 0x0020),
        (0x00a0, 0x00a0),
        (0x1680, 0x1680),
        (0x2000, 0x200a),
        (0x2028, 0x2029),
        (0x202f, 0x202f),
        (0x205f, 0x205f),
        (0x3000, 0x3000),
        (0xfeff, 0xfeff),
    ]
}

pub(super) fn complement_code_point_ranges(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let mut result = Vec::new();
    let mut next = 0u32;
    for (start, end) in sorted {
        if next < start {
            result.push((next, start - 1));
        }
        next = next.max(end.saturating_add(1));
    }
    if next <= 0x10ffff {
        result.push((next, 0x10ffff));
    }
    result
}

