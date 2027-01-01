#include "sk/papyrus/Pex.h"

#include <algorithm>
#include <cctype>
#include <cstring>
#include <stdexcept>

namespace sk::papyrus
{
	std::string Lower(std::string a_s)
	{
		std::transform(a_s.begin(), a_s.end(), a_s.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
		return a_s;
	}

	namespace
	{
		struct OpInfo
		{
			int  fixed;
			bool varargs;
		};
		constexpr OpInfo kOps[] = {
			{ 0, false }, { 3, false }, { 3, false }, { 3, false }, { 3, false }, { 3, false }, { 3, false }, { 3, false },
			{ 3, false }, { 3, false }, { 2, false }, { 2, false }, { 2, false }, { 2, false }, { 2, false }, { 3, false },
			{ 3, false }, { 3, false }, { 3, false }, { 3, false }, { 1, false }, { 2, false }, { 2, false }, { 3, true },
			{ 2, true }, { 3, true }, { 1, false }, { 3, false }, { 3, false }, { 3, false }, { 2, false }, { 2, false },
			{ 3, false }, { 3, false }, { 4, false }, { 4, false },
		};
		static_assert(sizeof(kOps) / sizeof(kOps[0]) == static_cast<int>(Op::kCount));

		class Reader
		{
		public:
			explicit Reader(const std::vector<std::uint8_t>& a_b) :
				_b(a_b) {}

			std::uint8_t U8()
			{
				Need(1);
				return _b[_p++];
			}
			std::uint16_t U16()
			{
				Need(2);
				const std::uint16_t v = static_cast<std::uint16_t>(_b[_p] << 8 | _b[_p + 1]);
				_p += 2;
				return v;
			}
			std::uint32_t U32()
			{
				Need(4);
				const std::uint32_t v = static_cast<std::uint32_t>(_b[_p]) << 24 | static_cast<std::uint32_t>(_b[_p + 1]) << 16 |
				                        static_cast<std::uint32_t>(_b[_p + 2]) << 8 | _b[_p + 3];
				_p += 4;
				return v;
			}
			std::uint64_t U64()
			{
				const std::uint64_t hi = U32();
				return hi << 32 | U32();
			}
			std::string WStr()
			{
				const auto n = U16();
				Need(n);
				std::string s(reinterpret_cast<const char*>(_b.data() + _p), n);
				_p += n;
				return s;
			}
			void Skip(std::size_t a_n)
			{
				Need(a_n);
				_p += a_n;
			}

		private:
			void Need(std::size_t a_n) const
			{
				if (_p + a_n > _b.size()) {
					throw std::runtime_error("truncated .pex");
				}
			}
			const std::vector<std::uint8_t>& _b;
			std::size_t                      _p{ 0 };
		};

		class Parser
		{
		public:
			explicit Parser(const std::vector<std::uint8_t>& a_b) :
				_r(a_b) {}

			Script Run()
			{
				if (_r.U32() != 0xFA57C0DE) {
					throw std::runtime_error("not a Skyrim .pex (bad magic)");
				}
				_r.U8(), _r.U8(), _r.U16(), _r.U64();
				_r.WStr(), _r.WStr(), _r.WStr();  // source, user, machine
				const auto count = _r.U16();
				_strings.reserve(count);
				for (std::uint16_t i = 0; i < count; ++i) {
					_strings.push_back(_r.WStr());
				}
				if (_r.U8()) {  // debug info
					_r.U64();
					for (auto n = _r.U16(); n; --n) {
						_r.U16(), _r.U16(), _r.U16(), _r.U8();
						_r.Skip(2u * _r.U16());
					}
				}
				for (auto n = _r.U16(); n; --n) {  // user flags
					_r.U16(), _r.U8();
				}
				if (_r.U16() < 1) {
					throw std::runtime_error("no object in .pex");
				}
				Script s;
				s.name = Str();
				_r.U32();  // object size
				s.parent = Str();
				Str();     // doc
				_r.U32();  // user flags
				s.autoState = Str();
				for (auto n = _r.U16(); n; --n) {
					Variable v;
					v.name = Str();
					v.type = Str();
					_r.U32();
					v.initial = Value();
					s.variables.push_back(std::move(v));
				}
				for (auto n = _r.U16(); n; --n) {
					Property p;
					p.name = Str();
					p.type = Str();
					Str(), _r.U32();
					const auto flags = _r.U8();
					if (flags & 4) {
						p.isAuto = true;
						p.autoVar = Str();
					} else {
						if (flags & 1) p.getter = Fn(p.name + ".get");
						if (flags & 2) p.setter = Fn(p.name + ".set");
					}
					s.properties.push_back(std::move(p));
				}
				for (auto n = _r.U16(); n; --n) {
					auto  state = Lower(Str());
					auto& fns = s.states[state];
					for (auto m = _r.U16(); m; --m) {
						auto name = Str();
						fns[Lower(name)] = Fn(name);
					}
				}
				return s;
			}

		private:
			const std::string& Str()
			{
				const auto i = _r.U16();
				if (i >= _strings.size()) {
					throw std::runtime_error("string index out of range");
				}
				return _strings[i];
			}

			Arg Value()
			{
				Arg a;
				switch (_r.U8()) {
				case 0: break;
				case 1: a.kind = Arg::Kind::kIdent, a.s = Str(); break;
				case 2: a.kind = Arg::Kind::kString, a.s = Str(); break;
				case 3: a.kind = Arg::Kind::kInt, a.i = static_cast<std::int32_t>(_r.U32()); break;
				case 4: {
					a.kind = Arg::Kind::kFloat;
					const auto bits = _r.U32();
					std::memcpy(&a.f, &bits, 4);
					break;
				}
				case 5: a.kind = Arg::Kind::kBool, a.b = _r.U8() != 0; break;
				default: throw std::runtime_error("bad operand type");
				}
				return a;
			}

			Function Fn(std::string a_name)
			{
				Function f;
				f.name = std::move(a_name);
				f.returnType = Str();
				Str(), _r.U32();
				const auto flags = _r.U8();
				f.isGlobal = flags & 1;
				f.isNative = flags & 2;
				for (auto n = _r.U16(); n; --n) {
					auto name = Str();
					f.params.emplace_back(name, Str());
				}
				for (auto n = _r.U16(); n; --n) {
					auto name = Str();
					f.locals.emplace_back(name, Str());
				}
				for (auto n = _r.U16(); n; --n) {
					Instruction ins;
					const auto  op = _r.U8();
					if (op >= static_cast<std::uint8_t>(Op::kCount)) {
						throw std::runtime_error("bad opcode");
					}
					ins.op = static_cast<Op>(op);
					for (int k = 0; k < kOps[op].fixed; ++k) {
						ins.args.push_back(Value());
					}
					if (kOps[op].varargs) {
						const auto extra = Value();
						for (int k = 0; k < extra.i; ++k) {
							ins.args.push_back(Value());
						}
					}
					f.code.push_back(std::move(ins));
				}
				return f;
			}

			Reader                   _r;
			std::vector<std::string> _strings;
		};
	}

	std::optional<Script> Load(const std::vector<std::uint8_t>& a_data, std::string* a_error)
	{
		try {
			return Parser(a_data).Run();
		} catch (const std::exception& e) {
			if (a_error) {
				*a_error = e.what();
			}
			return std::nullopt;
		}
	}
}
