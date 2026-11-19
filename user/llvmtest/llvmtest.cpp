// LLVM smoke test (M18d-4): build `i32 f(i32 a, i32 b)` in memory, optimise it with the new pass
// manager, and compile it for x86-64 to assembly and to an ELF object, all on rustos.
#include "llvm/ADT/SmallString.h"
#include "llvm/ADT/SmallVector.h"
#include "llvm/IR/IRBuilder.h"
#include "llvm/IR/LLVMContext.h"
#include "llvm/IR/LegacyPassManager.h"
#include "llvm/IR/Module.h"
#include "llvm/IR/Verifier.h"
#include "llvm/MC/TargetRegistry.h"
#include "llvm/Passes/PassBuilder.h"
#include "llvm/Support/CodeGen.h"
#include "llvm/Support/TargetSelect.h"
#include "llvm/Support/raw_ostream.h"
#include "llvm/Target/TargetMachine.h"
#include "llvm/Target/TargetOptions.h"
#include "llvm/TargetParser/Triple.h"
#include <stdio.h>
#include <string.h>

using namespace llvm;
static int failures;
#define CHECK(c) do { if (!(c)) { printf("FAILED line %d: %s\n", __LINE__, #c); failures++; } } while (0)

int main() {
    LLVMInitializeX86TargetInfo(); LLVMInitializeX86Target(); LLVMInitializeX86TargetMC();
    LLVMInitializeX86AsmPrinter(); LLVMInitializeX86AsmParser();

    LLVMContext ctx;
    auto mod = std::make_unique<Module>("m", ctx);
    Triple triple("x86_64-unknown-none-elf");
    mod->setTargetTriple(triple);
    auto *i32 = Type::getInt32Ty(ctx);
    auto *fty = FunctionType::get(i32, {i32, i32}, false);
    auto *f = Function::Create(fty, Function::ExternalLinkage, "f", mod.get());
    IRBuilder<> b(BasicBlock::Create(ctx, "entry", f));
    Value *six = b.getInt32(6), *seven = b.getInt32(7);
    Value *k = b.CreateMul(six, seven);               // folds to 42
    Value *sum = b.CreateAdd(f->getArg(0), f->getArg(1));
    b.CreateRet(b.CreateAdd(sum, k));
    CHECK(!verifyModule(*mod, &errs()));

    // optimise: the multiplication must be folded
    PassBuilder pb;
    LoopAnalysisManager lam; FunctionAnalysisManager fam; CGSCCAnalysisManager cgam; ModuleAnalysisManager mam;
    pb.registerModuleAnalyses(mam); pb.registerCGSCCAnalyses(cgam); pb.registerFunctionAnalyses(fam);
    pb.registerLoopAnalyses(lam); pb.crossRegisterProxies(lam, fam, cgam, mam);
    ModulePassManager mpm = pb.buildPerModuleDefaultPipeline(OptimizationLevel::O2);
    mpm.run(*mod, mam);
    std::string ir; raw_string_ostream irs(ir); mod->print(irs, nullptr); irs.flush();
    CHECK(ir.find("mul") == std::string::npos);
    CHECK(ir.find("42") != std::string::npos);

    std::string err;
    const Target *t = TargetRegistry::lookupTarget(triple, err);
    CHECK(t != nullptr);
    if (!t) { printf("lookupTarget: %s\n", err.c_str()); return 1; }
    TargetOptions opts;
    std::unique_ptr<TargetMachine> tm(t->createTargetMachine(triple, "x86-64", "", opts, Reloc::PIC_));
    CHECK(tm != nullptr);
    if (!tm) return 1;
    mod->setDataLayout(tm->createDataLayout());

    for (auto kind : {CodeGenFileType::AssemblyFile, CodeGenFileType::ObjectFile}) {
        SmallString<0> buf; raw_svector_ostream os(buf);
        legacy::PassManager pm;
        bool bad = tm->addPassesToEmitFile(pm, os, nullptr, kind);
        CHECK(!bad);
        if (bad) continue;
        pm.run(*mod);
        if (kind == CodeGenFileType::AssemblyFile) {
            StringRef text = buf.str();
            CHECK(text.contains("f:") && text.contains("ret"));
            printf("--- assembly (%zu bytes) ---\n%.*s", (size_t)buf.size(), (int)text.size(), text.data());
        } else {
            CHECK(buf.size() > 64 && memcmp(buf.data(), "\x7f" "ELF", 4) == 0);
            printf("object file: %zu bytes\n", (size_t)buf.size());
        }
    }
    if (failures) { printf("llvmtest: %d failure(s)\n", failures); return 1; }
    printf("llvmtest ok\n");
    return 0;
}
