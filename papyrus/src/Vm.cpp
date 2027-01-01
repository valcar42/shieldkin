#include "sk/papyrus/Vm.h"

#include <algorithm>
#include <cmath>
#include <cstdio>

namespace sk::papyrus
{
	bool Value::Truthy() const
	{
		switch (t) {
		case T::kInt: return i != 0;
		case T::kFloat: return f != 0.0f;
		case T::kBool: return b;
		case T::kString: return !s.empty();
		case T::kObject: return h.form != 0;
		case T::kArray: return arr && !arr->empty();
		default: return false;
		}
	}

	std::int32_t Value::AsInt() const
	{
		switch (t) {
		case T::kInt: return i;
		case T::kFloat: return static_cast<std::int32_t>(f);
		case T::kBool: return b ? 1 : 0;
		case T::kString: return static_cast<std::int32_t>(std::strtol(s.c_str(), nullptr, 10));
		default: return 0;
		}
	}

	float Value::AsFloat() const
	{
		switch (t) {
		case T::kInt: return static_cast<float>(i);
		case T::kFloat: return f;
		case T::kBool: return b ? 1.0f : 0.0f;
		case T::kString: return std::strtof(s.c_str(), nullptr);
		default: return 0.0f;
		}
	}

	std::string Value::ToString() const
	{
		char buf[64];
		switch (t) {
		case T::kInt: return std::to_string(i);
		case T::kFloat: std::snprintf(buf, sizeof buf, "%f", f); return buf;
		case T::kBool: return b ? "True" : "False";
		case T::kString: return s;
		case T::kObject:
			std::snprintf(buf, sizeof buf, "[%s <%08X%s>]", type.c_str(), h.form, h.alias >= 0 ? (" alias " + std::to_string(h.alias)).c_str() : "");
			return h.form ? buf : "None";
		case T::kArray: return "[array of " + std::to_string(arr ? arr->size() : 0) + "]";
		default: return "None";
		}
	}

	Value DefaultOf(const std::string& a_type)
	{
		const auto t = Lower(a_type);
		if (t == "int") return Value::Int(0);
		if (t == "float") return Value::Float(0.0f);
		if (t == "bool") return Value::Bool(false);
		if (t == "string") return Value::Str("");
		return Value::None();
	}

	namespace
	{
		bool Equal(const Value& a, const Value& b)
		{
			using T = Value::T;
			if (a.IsNone() || b.IsNone()) {
				return a.IsNone() && b.IsNone();
			}
			if (a.t == T::kObject || b.t == T::kObject) {
				return a.t == b.t && a.h == b.h;
			}
			if (a.t == T::kString || b.t == T::kString) {
				return Lower(a.ToString()) == Lower(b.ToString());  // Papyrus string compare ignores case
			}
			if (a.t == T::kFloat || b.t == T::kFloat) {
				return a.AsFloat() == b.AsFloat();
			}
			if (a.t == T::kArray || b.t == T::kArray) {
				return a.arr == b.arr;
			}
			return a.AsInt() == b.AsInt();
		}

		int Compare(const Value& a, const Value& b)
		{
			using T = Value::T;
			if (a.t == T::kString && b.t == T::kString) {
				const auto x = Lower(a.s), y = Lower(b.s);
				return x < y ? -1 : x > y ? 1 : 0;
			}
			if (a.t == T::kFloat || b.t == T::kFloat) {
				const float x = a.AsFloat(), y = b.AsFloat();
				return x < y ? -1 : x > y ? 1 : 0;
			}
			const auto x = a.AsInt(), y = b.AsInt();
			return x < y ? -1 : x > y ? 1 : 0;
		}

		constexpr std::uint64_t kBudget = 2'000'000;  // instructions per run before a script is declared stuck
	}

	Vm::Vm(World& a_world, Loader a_loader) :
		_world(a_world), _loader(std::move(a_loader)) {}

	void Vm::Bind(const std::string& a_classMethod, Native a_fn) { _natives[Lower(a_classMethod)] = std::move(a_fn); }

	const Script* Vm::GetScript(const std::string& a_name)
	{
		const auto key = Lower(a_name);
		auto       it = _scripts.find(key);
		if (it == _scripts.end()) {
			std::optional<Script> s;
			if (auto bytes = _loader(key)) {
				std::string err;
				s = Load(*bytes, &err);
				if (!s) {
					errors.push_back("load " + key + ": " + err);
				}
			}
			it = _scripts.emplace(key, std::move(s)).first;
		}
		return it->second ? &*it->second : nullptr;
	}

	bool Vm::Extends(const std::string& a_script, const std::string& a_type)
	{
		const auto want = Lower(a_type);
		std::string cls = Lower(a_script);
		for (int depth = 0; depth < 32 && !cls.empty(); ++depth) {
			if (cls == want) {
				return true;
			}
			const auto* s = GetScript(cls);
			if (!s) {
				return false;
			}
			cls = Lower(s->parent);
		}
		return false;
	}

	std::string Vm::InstanceScriptFor(const Handle& a_h, const std::string& a_type)
	{
		const auto scripts = _world.ScriptsOn(a_h);
		for (auto it = scripts.rbegin(); it != scripts.rend(); ++it) {
			if (Extends(*it, a_type)) {
				return Lower(*it);
			}
		}
		return {};
	}

	Vm::Instance& Vm::GetInstance(const Handle& a_h, const std::string& a_script)
	{
		const auto key = std::make_pair(a_h, Lower(a_script));
		auto       it = _instances.find(key);
		if (it != _instances.end()) {
			return it->second;
		}
		Instance inst;
		// Variables of the whole script chain, then auto properties filled from the plugin (VMAD).
		std::string cls = key.second;
		for (int depth = 0; depth < 32 && !cls.empty(); ++depth) {
			const auto* s = GetScript(cls);
			if (!s) {
				break;
			}
			for (const auto& v : s->variables) {
				Value init = DefaultOf(v.type);
				switch (v.initial.kind) {
				case Arg::Kind::kInt: init = Value::Int(v.initial.i); break;
				case Arg::Kind::kFloat: init = Value::Float(v.initial.f); break;
				case Arg::Kind::kBool: init = Value::Bool(v.initial.b); break;
				case Arg::Kind::kString: init = Value::Str(v.initial.s); break;
				default: break;
				}
				inst.vars.emplace(Lower(v.name), init);
			}
			for (const auto& p : s->properties) {
				if (p.isAuto) {
					if (auto v = _world.PropertyValue(a_h, key.second, p.name)) {
						Value val = *v;
						if (val.t == Value::T::kObject && val.type.empty()) {
							val.type = Lower(p.type);
						}
						if (val.t == Value::T::kArray && val.arr) {  // the instance's own copy, elements typed as declared ("Actor[]")
							val.arr = std::make_shared<std::vector<Value>>(*val.arr);
							const auto elem = Lower(p.type.substr(0, p.type.find("[]")));
							for (auto& e : *val.arr) {
								if (e.t == Value::T::kObject && e.type.empty()) e.type = elem;
							}
						}
						inst.vars[Lower(p.autoVar)] = val;
					}
				}
			}
			cls = Lower(s->parent);
		}
		auto& created = _instances.emplace(key, std::move(inst)).first->second;  // map: stays valid while OnInit runs
		_world.InstanceCreated(a_h, key.second);
		return created;
	}

	const Function* Vm::Find(const std::string& a_start, const Handle* a_h, const std::string& a_method, std::string* a_owner)
	{
		const auto method = Lower(a_method);
		std::string state;
		if (a_h) {  // the instance's current state ("::State" is the compiler-generated state variable)
			auto& inst = GetInstance(*a_h, a_start);
			if (auto it = inst.vars.find("::state"); it != inst.vars.end()) {
				state = Lower(it->second.s);
			}
		}
		std::string cls = Lower(a_start);
		for (int depth = 0; depth < 32 && !cls.empty(); ++depth) {
			const auto* s = GetScript(cls);
			if (!s) {
				return nullptr;
			}
			for (const auto& st : { state, std::string() }) {
				auto sit = s->states.find(st);
				if (sit == s->states.end()) {
					continue;
				}
				if (auto fit = sit->second.find(method); fit != sit->second.end()) {
					if (a_owner) {
						*a_owner = s->name;
					}
					return &fit->second;
				}
				if (st.empty()) {
					break;
				}
			}
			cls = Lower(s->parent);
		}
		return nullptr;
	}

	Vm::Frame Vm::MakeFrame(const Script* a_script, const Function* a_fn, const Handle& a_self, const std::string& a_selfScript, std::vector<Value>& a_args)
	{
		Frame f;
		f.script = a_script;
		f.fn = a_fn;
		f.self = a_self;
		f.selfScript = Lower(a_selfScript);
		for (std::size_t k = 0; k < a_fn->params.size(); ++k) {
			const auto name = Lower(a_fn->params[k].first);
			f.types[name] = Lower(a_fn->params[k].second);
			f.locals[name] = k < a_args.size() ? a_args[k] : DefaultOf(a_fn->params[k].second);
		}
		for (const auto& [n, t] : a_fn->locals) {
			f.types[Lower(n)] = Lower(t);
			f.locals[Lower(n)] = DefaultOf(t);
		}
		std::string cls = f.selfScript;  // instance variable types, for casts into them
		for (int depth = 0; depth < 32 && !cls.empty(); ++depth) {
			const auto* s = GetScript(cls);
			if (!s) break;
			for (const auto& v : s->variables) f.types.emplace(Lower(v.name), Lower(v.type));
			cls = Lower(s->parent);
		}
		return f;
	}

	bool Vm::PushCall(Thread& a_t, const Value& a_self, const std::string& a_startType, const std::string& a_method,
		std::vector<Value> a_args, const std::string& a_dest, bool a_parentOnly, const std::string& a_fromScript)
	{
		++stats.calls;
		const bool  isObject = a_self.t == Value::T::kObject && a_self.h.form;
		std::string instScript = isObject ? InstanceScriptFor(a_self.h, a_startType) : std::string();
		std::string start = instScript.empty() ? Lower(a_startType) : instScript;
		if (a_parentOnly) {
			const auto* from = GetScript(a_fromScript);
			start = from ? Lower(from->parent) : std::string();
		}
		std::string     owner;
		const Function* fn = Find(start, isObject && !instScript.empty() ? &a_self.h : nullptr, a_method, &owner);
		if (!fn) {
			return false;
		}
		if (fn->isNative) {
			++stats.nativeCalls;
			NativeCall call{ owner, fn->name, a_self, std::move(a_args) };
			auto       it = _natives.find(Lower(owner + "." + fn->name));
			Value      ret = DefaultOf(fn->returnType);
			if (it == _natives.end()) {
				++stats.unbound;
				++stats.unboundByName[owner + "." + fn->name];
			} else {
				auto r = it->second(call);
				if (r.ret.t != Value::T::kNone) {
					ret = r.ret;
				}
				if (r.wait >= 0.0) {
					a_t.wakeAt = _now + r.wait;
				}
			}
			if (!a_t.stack.empty() && !a_dest.empty()) {
				Write(a_t.stack.back(), a_dest, ret);
			}
			return true;
		}
		Frame f = MakeFrame(GetScript(owner), fn, a_self.h, instScript.empty() ? owner : instScript, a_args);
		f.retDest = a_dest;
		a_t.stack.push_back(std::move(f));
		return true;
	}

	Value Vm::Read(Frame& a_f, const Arg& a_a)
	{
		switch (a_a.kind) {
		case Arg::Kind::kInt: return Value::Int(a_a.i);
		case Arg::Kind::kFloat: return Value::Float(a_a.f);
		case Arg::Kind::kBool: return Value::Bool(a_a.b);
		case Arg::Kind::kString: return Value::Str(a_a.s);
		case Arg::Kind::kNone: return Value::None();
		case Arg::Kind::kIdent: break;
		}
		const auto name = Lower(a_a.s);
		if (name == "self") {
			return Value::Obj(a_f.self, a_f.selfScript);
		}
		if (name == "::nonevar") {
			return Value::None();
		}
		if (auto it = a_f.locals.find(name); it != a_f.locals.end()) {
			return it->second;
		}
		auto& inst = GetInstance(a_f.self, a_f.selfScript);
		if (auto it = inst.vars.find(name); it != inst.vars.end()) {
			return it->second;
		}
		if (name == "::state") {  // implicit: every script has a current state, "" until GotoState
			return Value::Str("");
		}
		Error(a_f, "unknown identifier " + a_a.s);
		return Value::None();
	}

	void Vm::Write(Frame& a_f, const std::string& a_name, Value a_v)
	{
		const auto name = Lower(a_name);
		if (name.empty() || name == "::nonevar") {
			return;
		}
		if (auto it = a_f.locals.find(name); it != a_f.locals.end()) {
			it->second = std::move(a_v);
			return;
		}
		GetInstance(a_f.self, a_f.selfScript).vars[name] = std::move(a_v);
	}

	// Where a variable's value came from, for error messages ("GetReference() on ::Alias_Boss_var"):
	// the last instruction before `a_before` that wrote it, followed back through temporaries and locals
	// (script variables and properties are named as they are).
	std::string Vm::Origin(const Frame& a_f, const std::string& a_var, std::size_t a_before, int a_depth) const
	{
		if (!a_f.fn || a_depth > 6 || Lower(a_var) == "self" || Lower(a_var).rfind("::", 0) == 0 && Lower(a_var).rfind("::temp", 0) != 0) return a_var;
		const auto& code = a_f.fn->code;
		for (std::size_t k = std::min(a_before, code.size()); k-- > 0;) {
			const auto& A = code[k].args;
			auto        writes = [&](std::size_t i) { return i < A.size() && Lower(A[i].s) == Lower(a_var); };
			switch (code[k].op) {
			case Op::kAssign:
			case Op::kCast:
				if (writes(0)) return A.size() > 1 ? Origin(a_f, A[1].s, k, a_depth + 1) : a_var;
				break;
			case Op::kCallMethod:
				if (writes(2)) return A[0].s + "() on " + Origin(a_f, A[1].s, k, a_depth + 1);
				break;
			case Op::kCallStatic:
				if (writes(2)) return A[0].s + "." + A[1].s + "()";
				break;
			case Op::kPropGet:
				if (writes(2)) return Origin(a_f, A[1].s, k, a_depth + 1) + "." + A[0].s;
				break;
			case Op::kArrayGetElement:
				if (writes(0)) return Origin(a_f, A[1].s, k, a_depth + 1) + "[]";
				break;
			default:
				break;
			}
		}
		return a_var;  // a parameter, or set before this point in a loop
	}

	std::string Vm::SelfId(const Frame& a_f)
	{
		char b[24];
		std::snprintf(b, sizeof b, a_f.self.alias >= 0 ? "%08X:%d" : "%08X", a_f.self.form, a_f.self.alias);
		return b;
	}

	void Vm::Error(const Frame& a_f, const std::string& a_msg)
	{
		++stats.errors;
		if (errors.size() < 1000) {
			errors.push_back((a_f.script ? a_f.script->name : std::string("?")) + "." + (a_f.fn ? a_f.fn->name : std::string("?")) + ": " + a_msg);
		}
	}

	void Vm::Return(Thread& a_t, Value a_v)
	{
		const std::string dest = a_t.stack.back().retDest;
		a_t.stack.pop_back();
		if (!a_t.stack.empty() && !dest.empty()) {
			Write(a_t.stack.back(), dest, std::move(a_v));
		}
	}

	void Vm::Run(Thread& a_t)
	{
		std::uint64_t budget = kBudget;
		while (!a_t.stack.empty()) {
			if (a_t.wakeAt > _now) {
				return;  // latent native: resume on a later Tick
			}
			if (--budget == 0) {
				Error(a_t.stack.back(), "script exceeded its instruction budget (stuck loop?); thread stopped");
				a_t.stack.clear();
				return;
			}
			Frame& f = a_t.stack.back();
			if (f.pc >= f.fn->code.size()) {
				Return(a_t, DefaultOf(f.fn->returnType));
				continue;
			}
			const Instruction& ins = f.fn->code[f.pc++];
			const auto&        A = ins.args;
			++stats.instructions;
			switch (ins.op) {
			case Op::kNop: break;
			case Op::kIAdd: Write(f, A[0].s, Value::Int(Read(f, A[1]).AsInt() + Read(f, A[2]).AsInt())); break;
			case Op::kFAdd: Write(f, A[0].s, Value::Float(Read(f, A[1]).AsFloat() + Read(f, A[2]).AsFloat())); break;
			case Op::kISub: Write(f, A[0].s, Value::Int(Read(f, A[1]).AsInt() - Read(f, A[2]).AsInt())); break;
			case Op::kFSub: Write(f, A[0].s, Value::Float(Read(f, A[1]).AsFloat() - Read(f, A[2]).AsFloat())); break;
			case Op::kIMul: Write(f, A[0].s, Value::Int(Read(f, A[1]).AsInt() * Read(f, A[2]).AsInt())); break;
			case Op::kFMul: Write(f, A[0].s, Value::Float(Read(f, A[1]).AsFloat() * Read(f, A[2]).AsFloat())); break;
			case Op::kIDiv:
			case Op::kIMod:
				{
					const auto d = Read(f, A[2]).AsInt();
					if (d == 0) {
						Error(f, "integer divide by zero");
						Write(f, A[0].s, Value::Int(0));
					} else {
						const auto n = Read(f, A[1]).AsInt();
						Write(f, A[0].s, Value::Int(ins.op == Op::kIDiv ? n / d : n % d));
					}
					break;
				}
			case Op::kFDiv: Write(f, A[0].s, Value::Float(Read(f, A[1]).AsFloat() / Read(f, A[2]).AsFloat())); break;
			case Op::kNot: Write(f, A[0].s, Value::Bool(!Read(f, A[1]).Truthy())); break;
			case Op::kINeg: Write(f, A[0].s, Value::Int(-Read(f, A[1]).AsInt())); break;
			case Op::kFNeg: Write(f, A[0].s, Value::Float(-Read(f, A[1]).AsFloat())); break;
			case Op::kAssign: Write(f, A[0].s, Read(f, A[1])); break;
			case Op::kCast:
				{
					const Value src = Read(f, A[1]);
					auto        tit = f.types.find(Lower(A[0].s));
					const auto  type = tit != f.types.end() ? tit->second : std::string();
					Value       out = src;
					if (type == "int") out = Value::Int(src.AsInt());
					else if (type == "float") out = Value::Float(src.AsFloat());
					else if (type == "bool") out = Value::Bool(src.Truthy());
					else if (type == "string") out = Value::Str(src.ToString());
					else if (!type.empty() && type.find("[]") == std::string::npos) {
						if (src.t == Value::T::kObject && src.h.form) {
							const bool ok = !InstanceScriptFor(src.h, type).empty() || _world.IsA(src.h, type);
							out = ok ? Value::Obj(src.h, type) : Value::None();
						} else {
							out = Value::None();
						}
					}
					Write(f, A[0].s, out);
					break;
				}
			case Op::kCmpEq: Write(f, A[0].s, Value::Bool(Equal(Read(f, A[1]), Read(f, A[2])))); break;
			case Op::kCmpLt: Write(f, A[0].s, Value::Bool(Compare(Read(f, A[1]), Read(f, A[2])) < 0)); break;
			case Op::kCmpLe: Write(f, A[0].s, Value::Bool(Compare(Read(f, A[1]), Read(f, A[2])) <= 0)); break;
			case Op::kCmpGt: Write(f, A[0].s, Value::Bool(Compare(Read(f, A[1]), Read(f, A[2])) > 0)); break;
			case Op::kCmpGe: Write(f, A[0].s, Value::Bool(Compare(Read(f, A[1]), Read(f, A[2])) >= 0)); break;
			case Op::kJmp: f.pc = f.pc - 1 + A[0].i; break;
			case Op::kJmpT:
				if (Read(f, A[0]).Truthy()) f.pc = f.pc - 1 + A[1].i;
				break;
			case Op::kJmpF:
				if (!Read(f, A[0]).Truthy()) f.pc = f.pc - 1 + A[1].i;
				break;
			case Op::kCallMethod:
			case Op::kCallParent:
			case Op::kCallStatic:
				{
					const bool        parent = ins.op == Op::kCallParent, isStatic = ins.op == Op::kCallStatic;
					const std::size_t first = parent ? 2 : 3;
					std::vector<Value> args;
					for (std::size_t k = first; k < A.size(); ++k) {
						args.push_back(Read(f, A[k]));
					}
					std::string method, dest, type;
					Value       self;
					if (isStatic) {
						type = A[0].s, method = A[1].s, dest = A[2].s;
					} else if (parent) {
						method = A[0].s, dest = A[1].s;
						self = Value::Obj(f.self, f.selfScript);
						type = f.script->name;
					} else {
						method = A[0].s, self = Read(f, A[1]), dest = A[2].s;
						if (self.IsNone()) {
							Error(f, "cannot call " + method + "() on a None object (" + Origin(f, A[1].s, f.pc - 1) + "; self " + SelfId(f) + ")");
							Write(f, dest, Value::None());
							break;
						}
						type = self.type;
					}
					const std::string from = f.script->name;
					if (!PushCall(a_t, self, type, method, std::move(args), dest, parent, from)) {
						Frame& cur = a_t.stack.back();
						Error(cur, "unknown function " + type + "." + method);
						Write(cur, dest, Value::None());
					}
					break;  // `f` may be invalid now (a frame was pushed)
				}
			case Op::kReturn: Return(a_t, Read(f, A[0])); break;
			case Op::kStrCat: Write(f, A[0].s, Value::Str(Read(f, A[1]).ToString() + Read(f, A[2]).ToString())); break;
			case Op::kPropGet:
			case Op::kPropSet:
				{
					const bool  get = ins.op == Op::kPropGet;
					const Value obj = Read(f, A[1]);
					if (obj.IsNone()) {
						Error(f, "cannot access property " + A[0].s + " on a None object (" + Origin(f, A[1].s, f.pc - 1) + "; self " + SelfId(f) + ")");
						if (get) Write(f, A[2].s, Value::None());
						break;
					}
					std::string inst = InstanceScriptFor(obj.h, obj.type);
					if (inst.empty()) inst = obj.type;
					const Property* prop = nullptr;
					std::string     cls = inst;
					for (int depth = 0; depth < 32 && !cls.empty() && !prop; ++depth) {
						const auto* s = GetScript(cls);
						if (!s) break;
						for (const auto& p : s->properties) {
							if (Lower(p.name) == Lower(A[0].s)) prop = &p;
						}
						cls = Lower(s->parent);
					}
					if (!prop) {
						Error(f, "unknown property " + obj.type + "." + A[0].s);
						if (get) Write(f, A[2].s, Value::None());
						break;
					}
					if (prop->isAuto) {
						auto& vars = GetInstance(obj.h, inst).vars;
						if (get) {
							auto it = vars.find(Lower(prop->autoVar));
							Write(f, A[2].s, it != vars.end() ? it->second : DefaultOf(prop->type));
						} else {
							vars[Lower(prop->autoVar)] = Read(f, A[2]);
						}
						break;
					}
					const auto& accessor = get ? prop->getter : prop->setter;
					if (!accessor) {
						Error(f, "property " + A[0].s + " has no " + (get ? "getter" : "setter"));
						break;
					}
					std::vector<Value> args;
					if (!get) args.push_back(Read(f, A[2]));
					const std::string dest = get ? A[2].s : std::string();
					Frame             nf = MakeFrame(GetScript(inst), &*accessor, obj.h, inst, args);
					nf.retDest = dest;
					a_t.stack.push_back(std::move(nf));
					break;
				}
			case Op::kArrayCreate:
				{
					auto       tit = f.types.find(Lower(A[0].s));
					std::string elem = tit != f.types.end() ? tit->second : std::string();
					if (auto p = elem.find("[]"); p != std::string::npos) elem.resize(p);
					Value arr;
					arr.t = Value::T::kArray;
					arr.arr = std::make_shared<std::vector<Value>>(static_cast<std::size_t>(std::max(0, Read(f, A[1]).AsInt())), DefaultOf(elem));
					Write(f, A[0].s, arr);
					break;
				}
			case Op::kArrayLength:
				{
					const Value arr = Read(f, A[1]);
					Write(f, A[0].s, Value::Int(arr.arr ? static_cast<std::int32_t>(arr.arr->size()) : 0));
					break;
				}
			case Op::kArrayGetElement:
				{
					const Value arr = Read(f, A[1]);
					const auto  i = Read(f, A[2]).AsInt();
					if (!arr.arr || i < 0 || i >= static_cast<std::int32_t>(arr.arr->size())) {
						Error(f, "array index " + std::to_string(i) + " out of range");
						Write(f, A[0].s, Value::None());
					} else {
						Write(f, A[0].s, (*arr.arr)[i]);
					}
					break;
				}
			case Op::kArraySetElement:
				{
					const Value arr = Read(f, A[0]);
					const auto  i = Read(f, A[1]).AsInt();
					if (!arr.arr || i < 0 || i >= static_cast<std::int32_t>(arr.arr->size())) {
						Error(f, "array index " + std::to_string(i) + " out of range");
					} else {
						(*arr.arr)[i] = Read(f, A[2]);
					}
					break;
				}
			case Op::kArrayFindElement:
			case Op::kArrayRFindElement:
				{
					const Value arr = Read(f, A[0]);
					const Value want = Read(f, A[2]);
					std::int32_t start = Read(f, A[3]).AsInt(), found = -1;
					const auto   n = arr.arr ? static_cast<std::int32_t>(arr.arr->size()) : 0;
					if (ins.op == Op::kArrayFindElement) {
						for (std::int32_t i = std::max(0, start); i < n && found < 0; ++i) {
							if (Equal((*arr.arr)[i], want)) found = i;
						}
					} else {
						for (std::int32_t i = start < 0 ? n - 1 : std::min(start, n - 1); i >= 0 && found < 0; --i) {
							if (Equal((*arr.arr)[i], want)) found = i;
						}
					}
					Write(f, A[1].s, Value::Int(found));
					break;
				}
			default:
				Error(f, "unsupported opcode");
				break;
			}
		}
	}

	bool Vm::Call(const Handle& a_h, const std::string& a_script, const std::string& a_function, std::vector<Value> a_args)
	{
		auto        t = std::make_unique<Thread>();
		std::string owner;
		const auto  inst = Lower(a_script);
		const auto* fn = Find(inst, &a_h, a_function, &owner);
		if (!fn || fn->isNative) {
			return false;
		}
		t->stack.push_back(MakeFrame(GetScript(owner), fn, a_h, inst, a_args));
		Run(*t);
		if (!t->stack.empty()) {
			_threads.push_back(std::move(t));
		}
		return true;
	}

	void Vm::SendEvent(const Handle& a_h, const std::string& a_event, std::vector<Value> a_args)
	{
		for (const auto& script : _world.ScriptsOn(a_h)) {
			Call(a_h, script, a_event, a_args);
		}
	}

	void Vm::Tick(double a_now)
	{
		_now = a_now;
		const auto n = _threads.size();
		for (std::size_t k = 0; k < n; ++k) {
			auto& t = *_threads[k];
			if (!t.stack.empty() && t.wakeAt <= _now) {
				Run(t);
			}
		}
		_threads.erase(std::remove_if(_threads.begin(), _threads.end(), [](const auto& t) { return t->stack.empty(); }), _threads.end());
	}
}
