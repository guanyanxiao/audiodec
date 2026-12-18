//! `fuzz-budget`：按 `fuzz/fuzz_budget.tsv` 复算 G4 的 fuzz 计时（03 第八编 8.2）。
//!
//! 为什么要这个命令：账本是人手追加的，`合计` 与 `全项目` 行是人工快照，
//! 秒数列才是原始数据。工具只认秒数列，把快照当交叉校验：
//! - 计入范围：`G4_TARGETS` 里的 target，且 `执行环境` 不以 `合计` 开头、target 不是 `全项目`；
//! - `aac_decode` 单列 M3.5 配额，不进 G4（09 C-28）；
//! - 判定取「机器求和」与「最新快照」的较小值，宁可保守也不虚报达标。
//!
//! 已知口径差：账本里有几行小额烟测在结论里写了"未计入预算"，机器只看秒数列会照加，
//! 所以两者必然有几百秒的差——本命令把差额打印出来，不假装它们相等。

use std::fs;

/// G4 的计时目标口径（wav/flac/mp3 + 探测全链路）。
const G4_TARGETS: &[&str] = &["wav_decode", "flac_decode", "mp3_decode", "decode_probe"];

/// 发版前的累计门槛：72 CPU 小时（03 8.2）。
const TARGET_SECONDS: u64 = 72 * 3600;

/// 求和与快照的差额告警下限（秒）；实际阈值取它与快照 1% 的较大者。
const DIVERGE_FLOOR: i64 = 1000;

/// 单行解析结果。
#[derive(Debug, PartialEq, Eq)]
enum Row {
    /// 计入秒数的真实运行。
    Run { target: String, seconds: u64 },
    /// `执行环境` 以 `合计` 开头的人工汇总行。
    Aggregate,
    /// `全项目` 行的累计快照/计数。
    Snapshot {
        date: String,
        env: String,
        seconds: u64,
        note: String,
    },
}

/// 汇总结果，纯数据、便于测试。
#[derive(Debug, Default)]
struct Totals {
    /// 每个 target 的计入秒数（按名字排序前的插入顺序，用 Vec 保证输出稳定）。
    per_target: Vec<(String, u64)>,
    /// G4 机器求和。
    g4: u64,
    /// `aac_decode` 单列。
    aac: u64,
    /// 落不进取值范围的 target（多半是拼错），只报警不参与求和。
    unknown: Vec<(String, u64)>,
    /// 最新 G4 快照。
    snapshot: Option<(String, u64, String)>,
}

fn add(map: &mut Vec<(String, u64)>, key: &str, seconds: u64) {
    match map.iter_mut().find(|(k, _)| k == key) {
        Some((_, v)) => *v += seconds,
        None => map.push((key.to_string(), seconds)),
    }
}

/// 解析一行；空行与 `#` 注释返回 `None`。
fn parse_row(line: &str, lineno: usize) -> Result<Option<Row>, String> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }
    let cols: Vec<&str> = trimmed.split('\t').collect();
    if cols.len() < 4 {
        return Err(format!(
            "第 {lineno} 行只有 {} 列（至少 日期/目标/执行环境/秒数）",
            cols.len()
        ));
    }
    let (target, env, secs_text) = (cols[1].trim(), cols[2].trim(), cols[3].trim());
    let seconds: u64 = secs_text
        .parse()
        .map_err(|_| format!("第 {lineno} 行秒数 `{secs_text}` 不是非负整数"))?;
    if target == "全项目" {
        return Ok(Some(Row::Snapshot {
            date: cols[0].trim().to_string(),
            env: env.to_string(),
            seconds,
            note: cols.get(4).map_or("", |s| s.trim()).to_string(),
        }));
    }
    if env.starts_with("合计") {
        return Ok(Some(Row::Aggregate));
    }
    Ok(Some(Row::Run {
        target: target.to_string(),
        seconds,
    }))
}

fn totalled(ledger: &str) -> Result<Totals, String> {
    let mut out = Totals::default();
    for (i, line) in ledger.lines().enumerate() {
        match parse_row(line, i + 1)? {
            None | Some(Row::Aggregate) => {}
            Some(Row::Snapshot {
                date,
                env,
                seconds,
                note,
            }) => {
                // 快照标题在 `执行环境` 列；只要 G4 快照，`连续夜跑计数` 那类不参与。
                if env.contains("G4 累计快照") || note.contains("G4 累计快照") {
                    out.snapshot = Some((date, seconds, note));
                }
            }
            Some(Row::Run { target, seconds }) => {
                if G4_TARGETS.contains(&target.as_str()) {
                    out.g4 += seconds;
                    add(&mut out.per_target, &target, seconds);
                } else if target == "aac_decode" {
                    out.aac += seconds;
                } else {
                    add(&mut out.unknown, &target, seconds);
                }
            }
        }
    }
    Ok(out)
}

/// 千分位，纯十进制、不引依赖。
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 百分比（一位小数），分母固定为 `TARGET_SECONDS`。
fn percent(seconds: u64) -> f64 {
    (seconds as f64) * 100.0 / (TARGET_SECONDS as f64)
}

/// 返回 `Ok(true)` 表示达标；`Ok(false)` 未达标；`Err` 表示账本读不了或格式坏了。
pub fn run() -> Result<bool, String> {
    let path = super::repo_root().join("fuzz").join("fuzz_budget.tsv");
    let ledger = fs::read_to_string(&path)
        .map_err(|e| format!("读不了 {}：{e}（账本缺失按未达标处理）", path.display()))?;
    let totals = totalled(&ledger)?;

    println!("账本：{}", path.display());
    println!(
        "计入范围：{}（`aac_decode` 单列，不进 G4）",
        G4_TARGETS.join(" / ")
    );
    for (target, seconds) in &totals.per_target {
        println!(
            "  {target:<14} {:>10} s（{:.1} h）",
            thousands(*seconds),
            (*seconds as f64) / 3600.0
        );
    }
    println!(
        "机器求和：{} s（{:.1} h）= 目标的 {:.1}%",
        thousands(totals.g4),
        (totals.g4 as f64) / 3600.0,
        percent(totals.g4)
    );
    if totals.aac > 0 {
        println!("aac 单列（M3.5）：{} s（不计入 G4）", thousands(totals.aac));
    }
    for (target, seconds) in &totals.unknown {
        println!("警告：`{target}` 不在 G4 口径内的未知 target，未计入求和（{seconds} s）");
    }
    decide(&totals)
}

/// 判定：`min(机器求和, 最新 G4 快照) ≥ 72 CPU 小时`。
///
/// 缺快照行按未达标处理——否则删掉快照就能绕开取小、回到虚高的求和口径。
fn decide(totals: &Totals) -> Result<bool, String> {
    let Some((date, snapshot, _)) = totals.snapshot.clone() else {
        println!("账本里没有 G4 累计快照行：视为未达标（03 8.2 要求有可交叉校验的快照行）");
        println!("判定：未达标（补写一行 `全项目` / `G4 累计快照` 后重跑本命令）");
        return Ok(false);
    };
    println!(
        "最新快照（{date}）：{} s = {:.1}%",
        thousands(snapshot),
        percent(snapshot)
    );
    let delta =
        i64::try_from(totals.g4).unwrap_or(i64::MAX) - i64::try_from(snapshot).unwrap_or(i64::MAX);
    println!(
        "机器求和 − 快照 = {delta:+} s（账本里标注\"未计入预算\"的小额烟测由人工排除，机器只看秒数列）"
    );
    // 取小判定的副作用：快照一旦忘记更新，旧值会被静默采用，CI 照旧绿。差得多就喊一声。
    if diverges(totals.g4, snapshot) {
        println!(
            "WARN: ledger sum and snapshot diverge（差额 {delta:+} s 超过 max({} s, 快照的 1%)）：快照可能过期，请核对并补写；判定仍取小",
            thousands(DIVERGE_FLOOR as u64)
        );
    }
    // 保守判定：两者取小，谁也不许单独把结论拉过线。
    let gate = totals.g4.min(snapshot);
    verdict(gate)
}

/// 差额告警阈值：`|求和 − 快照| > max(1000 s, 快照的 1%)` 就提示快照可能过期。
///
/// 只提示、不改判定——手写快照可以让人更严格地失败，但不能让人达标。
fn diverges(sum: u64, snapshot: u64) -> bool {
    let delta = (i64::try_from(sum).unwrap_or(i64::MAX)
        - i64::try_from(snapshot).unwrap_or(i64::MAX))
    .abs();
    let one_percent = (snapshot as f64 * 0.01) as i64;
    delta > DIVERGE_FLOOR.max(one_percent)
}

fn verdict(seconds: u64) -> Result<bool, String> {
    if seconds >= TARGET_SECONDS {
        println!(
            "判定：达标（{} s ≥ {} s，{} CPU 小时门槛）",
            thousands(seconds),
            thousands(TARGET_SECONDS),
            TARGET_SECONDS / 3600
        );
        Ok(true)
    } else {
        println!(
            "判定：未达标（{} s < {} s，还差 {} s ≈ {:.2} h）",
            thousands(seconds),
            thousands(TARGET_SECONDS),
            thousands(TARGET_SECONDS.saturating_sub(seconds)),
            ((TARGET_SECONDS - seconds) as f64) / 3600.0
        );
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# 注释行\n\
# 日期\t目标\t执行环境\t秒数\t结论\n\
2026-12-17\twav_decode\tGitHub Actions run 1\t3601\t正常\n\
2026-12-17\twav_decode\t合计\t3601\t人工汇总，不计\n\
2026-12-17\tmp3_decode\tGitHub Actions run 2（4 分片）\t14404\t正常\n\
2026-12-17\tflac_decode\t跑挂了的那轮\t0\t作废\n\
2026-12-17\taac_decode\tGitHub Actions run 3\t14404\tM3.5\n\
2026-12-17\ttypo_target\tGitHub Actions run 4\t60\t拼错了\n\
2026-12-17\t全项目\tG4 累计快照（259200s 目标）\t18005\t三条相加\n\
2026-12-18\t全项目\t连续夜跑计数（C-21/C-37 口径）\t2\t夜次\n";

    #[test]
    fn sums_without_double_counting() {
        let t = totalled(SAMPLE).expect("样例必须可解析");
        assert_eq!(t.g4, 3601 + 14404);
        assert_eq!(t.aac, 14404);
        assert_eq!(t.unknown, vec![("typo_target".to_string(), 60)]);
        // 合计行与 全项目 行都不进 per_target。
        assert_eq!(
            t.per_target,
            vec![
                ("wav_decode".to_string(), 3601),
                ("mp3_decode".to_string(), 14404),
                ("flac_decode".to_string(), 0),
            ]
        );
        let (date, snapshot, _) = t.snapshot.expect("要有 G4 快照");
        assert_eq!(date, "2026-12-17");
        assert_eq!(snapshot, 18005);
    }

    #[test]
    fn rejects_broken_rows() {
        assert!(totalled("2026-12-17\twav_decode\t只三列\n").is_err());
        assert!(totalled("2026-12-17\twav_decode\trun\t十二秒\tx\n").is_err());
    }

    #[test]
    fn gate_is_conservative() {
        assert!(verdict(TARGET_SECONDS).expect("达标"));
        assert!(!verdict(TARGET_SECONDS - 1).expect("未达标"));
    }

    #[test]
    fn missing_snapshot_fails_gate() {
        // 只有运行行、没有快照行：求和够也不许过（否则删快照即可绕开取小）。
        let ledger = "2026-12-17\twav_decode\tGitHub Actions run 1\t999999\t正常\n";
        let t = totalled(ledger).expect("样例必须可解析");
        assert!(t.snapshot.is_none());
        assert_eq!(t.g4, 999_999);
        assert!(!decide(&t).expect("缺快照不算错误，算未达标"));
    }

    #[test]
    fn divergence_warning_threshold() {
        // 当前账本的真实差额：661 s，低于 1000 s 下限，不吵。
        assert!(!diverges(414_820, 414_159));
        // 大账本看 1%：414,159 s 的 1% ≈ 4,141 s，3,000 s 不吵、5,000 s 要吵。
        assert!(!diverges(417_159, 414_159));
        assert!(diverges(419_159, 414_159));
        // 双向都算：快照反而更大也要提示（可能是快照被手工改高）。
        assert!(diverges(410_000, 414_159));
    }

    #[test]
    fn ledger_exists() {
        let path = super::super::repo_root()
            .join("fuzz")
            .join("fuzz_budget.tsv");
        assert!(path.is_file(), "账本必须在仓库里：{}", path.display());
    }
}
