#pragma once
// Minimal .pex assembler for tests (and later the DM quest builder): builds scripts in the same binary
// format the game's compiler emits, so the runtime is tested without any of Bethesda's files.

#include "sk/papyrus/Pex.h"

#include <cstdint>
#include <cstring>
#include <map>
#include <string>
#include <vector>

namespace sk::papyrus::test
{
	inline Arg Id(const std::string& s) { Arg a; a.kind = Arg::Kind::kIdent, a.s = s; return a; }
	inline Arg S(const std::string& s) { Arg a; a.kind = Arg::Kind::kString, a.s = s; return a; }
	inline Arg I(std::int32_t i) { Arg a; a.kind = Arg::Kind::kInt, a.i = i; return a; }
	inline Arg F(float f) { Arg a; a.kind = Arg::Kind::kFloat, a.f = f; return a; }
	inline Arg B(bool b) { Arg a; a.kind = Arg::Kind::kBool, a.b = b; return a; }
	inline Arg N() { return {}; }

	inline Instruction Ins(Op a_op, std::vector<Arg> a_args) { return { a_op, std::move(a_args) }; }

	class PexWriter
	{
	public:
		std::vector<std::uint8_t> Write(const Script& a_s)
		{
			_out.clear();
			_strings.clear();
			_index.clear();
			Collect(a_s);
			U32(0xFA57C0DE), U8(3), U8(2), U16(1), U64(0);
			WStr(a_s.name + ".psc"), WStr("test"), WStr("test");
			U16(static_cast<std::uint16_t>(_strings.size()));
			for (auto& s : _strings) WStr(s);
			U8(0);   // no debug info
			U16(0);  // no user flags
			U16(1);  // one object
			Str(a_s.name);
			U32(0);
			Str(a_s.parent), Str(""), U32(0), Str(a_s.autoState);
			U16(static_cast<std::uint16_t>(a_s.variables.size()));
			for (auto& v : a_s.variables) {
				Str(v.name), Str(v.type), U32(0), Val(v.initial);
			}
			U16(static_cast<std::uint16_t>(a_s.properties.size()));
			for (auto& p : a_s.properties) {
				Str(p.name), Str(p.type), Str(""), U32(0);
				U8(p.isAuto ? 4 : (p.getter ? 1 : 0) | (p.setter ? 2 : 0));
				if (p.isAuto) {
					Str(p.autoVar);
				} else {
					if (p.getter) Fn(*p.getter);
					if (p.setter) Fn(*p.setter);
				}
			}
			U16(static_cast<std::uint16_t>(a_s.states.size()));
			for (auto& [state, fns] : a_s.states) {
				Str(state);
				U16(static_cast<std::uint16_t>(fns.size()));
				for (auto& [name, fn] : fns) {
					Str(fn.name);
					Fn(fn);
				}
			}
			return _out;
		}

	private:
		void Add(const std::string& s)
		{
			if (!_index.count(s)) {
				_index[s] = static_cast<std::uint16_t>(_strings.size());
				_strings.push_back(s);
			}
		}
		void CollectFn(const Function& f)
		{
			Add(f.name), Add(f.returnType), Add("");
			for (auto& [n, t] : f.params) Add(n), Add(t);
			for (auto& [n, t] : f.locals) Add(n), Add(t);
			for (auto& i : f.code)
				for (auto& a : i.args)
					if (a.kind == Arg::Kind::kIdent || a.kind == Arg::Kind::kString) Add(a.s);
		}
		void Collect(const Script& s)
		{
			Add(s.name), Add(s.parent), Add(""), Add(s.autoState);
			for (auto& v : s.variables) Add(v.name), Add(v.type), (v.initial.kind == Arg::Kind::kString ? Add(v.initial.s) : void());
			for (auto& p : s.properties) {
				Add(p.name), Add(p.type), Add(p.autoVar);
				if (p.getter) CollectFn(*p.getter);
				if (p.setter) CollectFn(*p.setter);
			}
			for (auto& [st, fns] : s.states) {
				Add(st);
				for (auto& [n, f] : fns) CollectFn(f);
			}
		}
		void Fn(const Function& f)
		{
			Str(f.returnType), Str(""), U32(0), U8((f.isGlobal ? 1 : 0) | (f.isNative ? 2 : 0));
			U16(static_cast<std::uint16_t>(f.params.size()));
			for (auto& [n, t] : f.params) Str(n), Str(t);
			U16(static_cast<std::uint16_t>(f.locals.size()));
			for (auto& [n, t] : f.locals) Str(n), Str(t);
			U16(static_cast<std::uint16_t>(f.code.size()));
			for (auto& i : f.code) {
				U8(static_cast<std::uint8_t>(i.op));
				const std::size_t fixed = Fixed(i.op);
				for (std::size_t k = 0; k < fixed && k < i.args.size(); ++k) Val(i.args[k]);
				if (i.op == Op::kCallMethod || i.op == Op::kCallParent || i.op == Op::kCallStatic) {
					Val(I(static_cast<std::int32_t>(i.args.size() - fixed)));
					for (std::size_t k = fixed; k < i.args.size(); ++k) Val(i.args[k]);
				}
			}
		}
		static std::size_t Fixed(Op op)
		{
			switch (op) {
			case Op::kNop: return 0;
			case Op::kJmp: case Op::kReturn: return 1;
			case Op::kNot: case Op::kINeg: case Op::kFNeg: case Op::kAssign: case Op::kCast: case Op::kJmpT: case Op::kJmpF:
			case Op::kCallParent: case Op::kArrayCreate: case Op::kArrayLength: return 2;
			case Op::kArrayFindElement: case Op::kArrayRFindElement: return 4;
			default: return 3;
			}
		}
		void Val(const Arg& a)
		{
			switch (a.kind) {
			case Arg::Kind::kNone: U8(0); break;
			case Arg::Kind::kIdent: U8(1), Str(a.s); break;
			case Arg::Kind::kString: U8(2), Str(a.s); break;
			case Arg::Kind::kInt: U8(3), U32(static_cast<std::uint32_t>(a.i)); break;
			case Arg::Kind::kFloat: { std::uint32_t b; std::memcpy(&b, &a.f, 4); U8(4), U32(b); break; }
			case Arg::Kind::kBool: U8(5), U8(a.b); break;
			}
		}
		void Str(const std::string& s) { U16(_index.at(s)); }
		void WStr(const std::string& s) { U16(static_cast<std::uint16_t>(s.size())); _out.insert(_out.end(), s.begin(), s.end()); }
		void U8(std::uint8_t v) { _out.push_back(v); }
		void U16(std::uint16_t v) { U8(v >> 8), U8(v & 0xFF); }
		void U32(std::uint32_t v) { U16(v >> 16), U16(v & 0xFFFF); }
		void U64(std::uint64_t v) { U32(static_cast<std::uint32_t>(v >> 32)), U32(static_cast<std::uint32_t>(v)); }

		std::vector<std::uint8_t>            _out;
		std::vector<std::string>             _strings;
		std::map<std::string, std::uint16_t> _index;
	};
}
