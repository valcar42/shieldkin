#pragma once
// Server-side Papyrus runtime (docs/design/world-model.md): runs Skyrim's original compiled quest
// scripts without the game. Engine calls ("natives") are bound by the server to its world model;
// unbound natives return a default value and are counted, so coverage can be measured per quest.

#include "sk/papyrus/Pex.h"

#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <vector>

namespace sk::papyrus
{
	// A game object a script can be attached to: a form, or a quest alias (form = the quest).
	struct Handle
	{
		std::uint32_t form{ 0 };
		std::int32_t  alias{ -1 };
		bool operator<(const Handle& o) const { return form != o.form ? form < o.form : alias < o.alias; }
		bool operator==(const Handle& o) const { return form == o.form && alias == o.alias; }
	};

	struct Value
	{
		enum class T : std::uint8_t { kNone, kInt, kFloat, kBool, kString, kObject, kArray };
		T                                   t{ T::kNone };
		std::int32_t                        i{ 0 };
		float                               f{ 0.0f };
		bool                                b{ false };
		std::string                         s;
		Handle                              h;
		std::string                         type;  // object: script/form type, lower-case
		std::shared_ptr<std::vector<Value>> arr;

		static Value None() { return {}; }
		static Value Int(std::int32_t a_v) { Value v; v.t = T::kInt, v.i = a_v; return v; }
		static Value Float(float a_v) { Value v; v.t = T::kFloat, v.f = a_v; return v; }
		static Value Bool(bool a_v) { Value v; v.t = T::kBool, v.b = a_v; return v; }
		static Value Str(std::string a_v) { Value v; v.t = T::kString, v.s = std::move(a_v); return v; }
		static Value Obj(Handle a_h, std::string a_type) { Value v; v.t = T::kObject, v.h = a_h, v.type = Lower(std::move(a_type)); return v; }

		bool        IsNone() const { return t == T::kNone || (t == T::kObject && h.form == 0); }
		bool        Truthy() const;
		std::int32_t AsInt() const;
		float       AsFloat() const;
		std::string ToString() const;
	};

	// The default value of a Papyrus type ("int" -> 0, "string" -> "", objects -> None).
	Value DefaultOf(const std::string& a_type);

	struct NativeCall
	{
		std::string        cls, method;  // the defining script, e.g. "Quest", "SetStage"
		Value              self;         // None for global natives
		std::vector<Value> args;
	};

	struct NativeResult
	{
		Value  ret;
		double wait{ -1.0 };  // latent: suspend the calling thread this many seconds (Utility.Wait)
	};

	using Native = std::function<NativeResult(NativeCall&)>;

	// What the world model gives the runtime.
	class World
	{
	public:
		virtual ~World() = default;
		// Scripts attached to an object (plugin VMAD), most specific last.
		virtual std::vector<std::string> ScriptsOn(const Handle& a_h) = 0;
		// A script property's value as set in the plugin (VMAD), if any.
		virtual std::optional<Value> PropertyValue(const Handle& a_h, const std::string& a_script, const std::string& a_prop) = 0;
		// Whether an object can be cast to a form type (e.g. "actor"); scripts are checked by the VM.
		virtual bool IsA(const Handle&, const std::string&) { return true; }
		// A script instance was just created (its variables and plugin properties set), e.g. to run OnInit.
		virtual void InstanceCreated(const Handle&, const std::string&) {}
	};

	class Vm
	{
	public:
		using Loader = std::function<std::optional<std::vector<std::uint8_t>>(const std::string& a_lowerName)>;

		Vm(World& a_world, Loader a_loader);

		// Binds a native by "Class.Method" (case-insensitive).
		void Bind(const std::string& a_classMethod, Native a_fn);

		// Starts a function on an object's attached script (a stage fragment, a method). Runs until it
		// finishes or waits. Returns false if the script or function doesn't exist.
		bool Call(const Handle& a_h, const std::string& a_script, const std::string& a_function, std::vector<Value> a_args = {});

		// Sends an event (OnInit, OnUpdate, ...) to every script attached to an object.
		void SendEvent(const Handle& a_h, const std::string& a_event, std::vector<Value> a_args = {});

		// Advances time; resumes threads whose wait has passed.
		void Tick(double a_now);
		double Now() const { return _now; }
		bool   Idle() const { return _threads.empty(); }
		// Drops all script instances and threads (a fresh world); loaded scripts stay cached.
		void   Reset()
		{
			_instances.clear();
			_threads.clear();
		}

		const Script* GetScript(const std::string& a_name);
		bool          Extends(const std::string& a_script, const std::string& a_type);

		struct Stats
		{
			std::uint64_t                         instructions{ 0 }, nativeCalls{ 0 }, unbound{ 0 }, errors{ 0 }, calls{ 0 };
			std::map<std::string, std::uint64_t>  unboundByName;
		};
		Stats                    stats;
		std::vector<std::string> errors;  // runtime errors (Papyrus logs and continues)

	private:
		struct Instance
		{
			std::map<std::string, Value> vars;  // lower-case
			std::string                  state;
		};
		struct Frame
		{
			const Script*                       script{ nullptr };
			const Function*                     fn{ nullptr };
			Handle                              self;
			std::string                         selfScript;  // the attached script (instance) this runs for
			std::map<std::string, Value>        locals;      // lower-case
			std::map<std::string, std::string>  types;       // lower-case name -> lower-case type
			std::size_t                         pc{ 0 };
			std::string                         retDest;     // caller's destination for our return value
		};
		struct Thread
		{
			std::vector<Frame> stack;
			double             wakeAt{ 0.0 };
		};

		Instance&      GetInstance(const Handle& a_h, const std::string& a_script);
		const Function* Find(const std::string& a_startScript, const Handle* a_h, const std::string& a_method, std::string* a_owner);
		std::string    InstanceScriptFor(const Handle& a_h, const std::string& a_type);
		bool           PushCall(Thread& a_t, const Value& a_self, const std::string& a_startType, const std::string& a_method,
					  std::vector<Value> a_args, const std::string& a_dest, bool a_parentOnly = false, const std::string& a_fromScript = {});
		Frame          MakeFrame(const Script* a_script, const Function* a_fn, const Handle& a_self, const std::string& a_selfScript, std::vector<Value>& a_args);
		void           Run(Thread& a_t);
		Value          Read(Frame& a_f, const Arg& a_a);
		void           Write(Frame& a_f, const std::string& a_name, Value a_v);
		void           Error(const Frame& a_f, const std::string& a_msg);
		std::string    Origin(const Frame& a_f, const std::string& a_var, std::size_t a_before, int a_depth = 0) const;
		static std::string SelfId(const Frame& a_f);
		void           Return(Thread& a_t, Value a_v);

		World&                                                   _world;
		Loader                                                   _loader;
		std::map<std::string, std::optional<Script>>             _scripts;
		std::map<std::pair<Handle, std::string>, Instance>       _instances;
		std::map<std::string, Native>                            _natives;
		std::vector<std::unique_ptr<Thread>>                     _threads;
		double                                                   _now{ 0.0 };
	};
}
