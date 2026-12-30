//! 寄存器机字节码反汇编器（阶段 10 M1）。
//!
//! 一次性切换没有 golden 对照——人工评审代表性函数的反汇编是编译器重写
//! 期间唯一的安全网。按 [`crate::reg::signature`] 的角色标注每个槽。

use crate::reg::{signature, Instruction, OpRole, Opcode};

impl std::fmt::Display for Opcode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

fn annotate(ins: &Instruction, slot_name: char, value: u16, role: OpRole) -> String {
    match role {
        OpRole::None => String::new(),
        OpRole::Reg | OpRole::Reg2 | OpRole::RegBase => {
            let prefix = match role {
                OpRole::Reg2 => format!("{slot_name}=<r{value},r{}>", value + 1),
                _ => format!("{slot_name}=r{value}"),
            };
            prefix
        }
        OpRole::Const => format!("{slot_name}=k{value}"),
        OpRole::Local => format!("{slot_name}=l{value}"),
        OpRole::FallbackLocal if value == 0 => String::new(),
        OpRole::FallbackLocal => format!("{slot_name}=l{}", value - 1),
        OpRole::Upvalue => format!("{slot_name}=u{value}"),
        OpRole::Func => format!("{slot_name}=fn{value}"),
        OpRole::Jump => format!("{slot_name}=>{value}"),
        OpRole::Handler => format!("{slot_name}=h{value}"),
        OpRole::Abrupt => format!("{slot_name}=aj{value}"),
        OpRole::Template => format!("{slot_name}=t{value}"),
        OpRole::ClassField => format!("{slot_name}=cf{value}"),
        OpRole::Ref => format!("{slot_name}=ref{value}"),
        OpRole::Count => format!("{slot_name}=#{value}"),
        OpRole::DisposeKind => format!("{slot_name}={}", if value == 0 { "sync" } else { "async" }),
        OpRole::Kind => format!("{slot_name}=kind{value}"),
    }
}

/// 反汇编一条指令（无换行）。
pub fn instruction(ins: &Instruction) -> String {
    let sig = signature(ins.op);
    let parts = [
        annotate(ins, 'a', ins.a, sig[0]),
        annotate(ins, 'b', ins.b, sig[1]),
        annotate(ins, 'c', ins.c, sig[2]),
        annotate(ins, 'd', ins.d, sig[3]),
    ];
    let operands = parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if operands.is_empty() {
        format!("{:?}", ins.op)
    } else {
        format!("{:?} {operands}", ins.op)
    }
}

/// 反汇编一个函数体（每行 `pc  instr`），供人工评审。
pub fn function(code: &[Instruction]) -> String {
    let mut out = String::new();
    for (pc, ins) in code.iter().enumerate() {
        out.push_str(&format!("{pc:4}  {}\n", instruction(ins)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::instruction;
    use crate::reg::{Instruction, Opcode};

    #[test]
    fn formats_roles() {
        assert_eq!(
            instruction(&Instruction::abc(Opcode::Add, 0, 1, 2)),
            "Add a=r0 b=r1 c=r2"
        );
        assert_eq!(
            instruction(&Instruction::a(Opcode::Return, 3)),
            "Return a=r3"
        );
        assert_eq!(instruction(&Instruction::new(Opcode::TryEnd)), "TryEnd");
        assert_eq!(
            instruction(&Instruction::abc(Opcode::Call, 2, 2, 1)),
            "Call a=r2 b=r2 c=#1"
        );
    }
}
