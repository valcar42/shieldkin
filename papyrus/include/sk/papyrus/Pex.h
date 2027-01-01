#pragma once
// Compiled Papyrus (.pex) for Skyrim: big-endian, version 3.x. Written from the publicly documented
// format (clean-room); see tools/re/pex.py for the matching Python reader and disassembler.

#include <cstdint>
#include <map>
#include <optional>
#include <string>
#include <utility>
#include <vector>

namespace sk::papyrus
{
	enum class Op : std::uint8_t
	{
		kNop, kIAdd, kFAdd, kISub, kFSub, kIMul, kFMul, kIDiv, kFDiv, kIMod, kNot, kINeg, kFNeg, kAssign, kCast,
		kCmpEq, kCmpLt, kCmpLe, kCmpGt, kCmpGe, kJmp, kJmpT, kJmpF, kCallMethod, kCallParent, kCallStatic, kReturn,
		kStrCat, kPropGet, kPropSet, kArrayCreate, kArrayLength, kArrayGetElement, kArraySetElement,
		kArrayFindElement, kArrayRFindElement,
		kCount
	};

	// An instruction operand: an identifier (variable) or a literal.
	struct Arg
	{
		enum class Kind : std::uint8_t { kNone, kIdent, kString, kInt, kFloat, kBool };
		Kind         kind{ Kind::kNone };
		std::string  s;  // identifier or string
		std::int32_t i{ 0 };
		float        f{ 0.0f };
		bool         b{ false };
	};

	struct Instruction
	{
		Op               op{ Op::kNop };
		std::vector<Arg> args;  // fixed operands, then any call arguments
	};

	struct Function
	{
		std::string                                      name, returnType;
		bool                                             isGlobal{ false }, isNative{ false };
		std::vector<std::pair<std::string, std::string>> params, locals;  // (name, type)
		std::vector<Instruction>                         code;
	};

	struct Variable
	{
		std::string name, type;
		Arg         initial;
	};

	struct Property
	{
		std::string             name, type, autoVar;
		bool                    isAuto{ false };
		std::optional<Function> getter, setter;
	};

	struct Script
	{
		std::string           name, parent, autoState;
		std::vector<Variable> variables;
		std::vector<Property> properties;
		// state (lower-case, "" = default) -> function (lower-case) -> function
		std::map<std::string, std::map<std::string, Function>> states;
	};

	std::string Lower(std::string a_s);

	// Parses a .pex; nullopt (and *a_error) if it isn't a valid Skyrim script.
	std::optional<Script> Load(const std::vector<std::uint8_t>& a_data, std::string* a_error = nullptr);
}
