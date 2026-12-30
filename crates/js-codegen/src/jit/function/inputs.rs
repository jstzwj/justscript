//! Reuse the function backend for closed argument expressions. Each incoming
//! binding becomes an SSA parameter. The call stays at its original VM PC.
use super::*;

pub struct CallInputs {
    code: Kernel,
    sources: Vec<Instruction>,
    outputs: Vec<(u16, usize)>,
}

impl CallInputs {
    pub fn compile(f: &BytecodeFunction, pc: usize, len: usize) -> Result<Self, String> {
        let tail = f.code.get(pc..).ok_or("missing input loads")?;
        if len > OUTPUTS || crate::trace::call_inputs(tail) != Some(len) {
            return Err("invalid call inputs".into());
        }
        let mut body = BytecodeFunction::new(f.span, "", PARAMS as u16);
        let mut sources = vec![];
        let mut outputs = vec![];
        for (id, &ins) in tail[..len].iter().enumerate() {
            let index = if matches!(
                ins.op,
                Opcode::LdaLocal | Opcode::LdaUpvalue | Opcode::LdaConst
            ) {
                let n = sources.len();
                sources.push(ins);
                body.code
                    .push(Instruction::ab(Opcode::LdaLocal, ins.a, n as u16));
                2 + n
            } else {
                body.code.push(ins);
                FIRST + id
            };
            body.register_count = body.register_count.max(ins.a + 1);
            outputs.push((ins.a, index));
        }
        body.code
            .push(Instruction::a(Opcode::Return, tail[len - 1].a));
        let sites = body
            .code
            .iter()
            .map(|&ins| Site {
                ins,
                intrinsic: false,
                target: None,
                alternate: None,
            })
            .collect();
        let plan = Body {
            func: &body,
            ids: (0..body.code.len()).map(Some).collect(),
            children: vec![],
        };
        let code = finish(&plan, sites, None)?;
        Ok(Self {
            code,
            sources,
            outputs,
        })
    }

    /// No register is published until every source and element was readable.
    pub fn run(
        &self,
        host: &mut impl Host,
        mut load: impl FnMut(Instruction) -> Option<Value>,
        regs: &mut [Value],
    ) -> Option<()> {
        let mut bank = [UNDEFINED; FIRST + OUTPUTS];
        let mut spills = Spills::new();
        for (slot, &ins) in bank[2..FIRST].iter_mut().zip(&self.sources) {
            *slot = spills.pack(&load(ins)?);
        }
        if self.code.invoke(host, &mut bank, &mut spills) == 0 {
            return None;
        }
        for &(reg, index) in &self.outputs {
            regs[reg as usize] = spills.unpack(bank[index]);
        }
        Some(())
    }
}
