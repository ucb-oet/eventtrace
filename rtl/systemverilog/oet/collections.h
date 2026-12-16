// oet's collections and their queries: Collection, Queue, Rob, and Map, and the views that where and order_by build.
// Part of oet.h.
#pragma once

#include "events.h"

namespace oet {

namespace detail {

// Whether the trace is open, so that oet::at queues handlers.
bool recording();
// Queues `handler` for `cycle` at `where`, as Library::queue does.
void queue(uint64_t cycle, CallSite where, std::function<void()> handler);
// Notes that the running handler touched `o`, whose staged effects must then go with an event emitted on it.
void touch(Object& o);
// The cycle whose handlers are running.
uint64_t current_cycle();
// `o` as messages name it, such as instruction#7.
std::string describe(const Object& o);

// A collection's declaration, which the library checks when the trace opens.
struct CollectionDecl {
  enum class Kind { Set, Queue, Rob, Map } kind;
  std::string name;
  std::optional<std::size_t> entries;  // none for a set, or a queue declared without entries
  uint64_t keys = 0;                   // a ROB's
};

// The tracker's collection C, registered as `decl` describes it; `sizes` are C's constructor arguments after its
// name.
template <class C, class... Sizes>
C make_collection(const CollectionDecl& decl, const char* name, Sizes... sizes);

}  // namespace detail

// Queues `handler` for `cycle`, an unsigned 64-bit value: it runs once the cycle is complete, with the other handlers
// of the cycle in the order their calls were declared, and reads the state from before the clock edge. Without
// +eventtrace, it does nothing.
template <class F>
void at(uint64_t cycle, CallSite where, F&& handler) {
  if (!detail::recording()) return;
  detail::queue(cycle, where, std::function<void()>(std::forward<F>(handler)));
}
// As at(cycle, where, handler), for a call with one index.
template <class F>
void at(uint64_t cycle, const Call& call, F&& handler) {
  at(cycle, CallSite{&call, 0, false}, std::forward<F>(handler));
}

// Stops the run with `message`, naming the running handler's call and cycle, as the library's own checks do: for
// the design's own checks, such as comparing the trace's state with the hardware's.
[[noreturn]] void fail(const std::string& message);

template <class T>
class View;

namespace detail {

// The queries that a view and every collection take, over Self's members() in order, which messages name as Self's
// name().
template <class T, class Self>
class Members {
 public:
  // The members for which `pred` holds, in order.
  template <class P>
  View<T> where(P&& pred) const {
    std::vector<T*> out;
    for (T* m : list())
      if (pred(*m)) out.push_back(m);
    return View<T>(std::move(out), label() + ".where(...)");
  }
  // Ranks the members by `key`, ascending; ties keep their order. A member whose key is unset stops the run.
  template <class K>
  View<T> order_by(K&& key) const {
    std::vector<T*> out = list();
    for (T* m : out)
      if (!is_set(key(*m))) fail(describe(*m) + " has no key to rank by in " + label());
    std::stable_sort(out.begin(), out.end(), [&](T* a, T* b) { return key(*a) < key(*b); });
    return View<T>(std::move(out), label() + ".order_by(...)");
  }

  // The one member; the run stops if there are none or several.
  T& only() const {
    if (list().size() != 1) fail("only found " + std::to_string(list().size()) + " members of " + label() + names());
    return *list().front();
  }
  // The first member; the run stops if there is none.
  T& head() const {
    if (list().empty()) fail("head found no members of " + label());
    return *list().front();
  }
  // The last member; the run stops if there is none.
  T& last() const {
    if (list().empty()) fail("last found no members of " + label());
    return *list().back();
  }
  // Member `k`, counting from 0; the run stops if there are not that many.
  T& at(std::size_t k) const {
    if (k >= list().size())
      fail("at(" + std::to_string(k) + ") found only " + std::to_string(list().size()) + " members of " + label() +
           names());
    return *list()[k];
  }
  std::size_t size() const { return list().size(); }
  bool empty() const { return list().empty(); }

  // Iterates over the members as references, so that a range-for loop sees T&.
  class iterator {
   public:
    using value_type = T;
    using difference_type = std::ptrdiff_t;
    iterator() = default;
    explicit iterator(typename std::vector<T*>::const_iterator i) : i_(i) {}
    T& operator*() const { return **i_; }
    T* operator->() const { return *i_; }
    iterator& operator++() {
      ++i_;
      return *this;
    }
    iterator operator++(int) {
      iterator old = *this;
      ++i_;
      return old;
    }
    bool operator==(const iterator&) const = default;

   private:
    typename std::vector<T*>::const_iterator i_;
  };
  iterator begin() const { return iterator(list().begin()); }
  iterator end() const { return iterator(list().end()); }

 private:
  const std::vector<T*>& list() const { return static_cast<const Self&>(*this).members(); }
  std::string label() const { return static_cast<const Self&>(*this).name(); }
  // The members' names, such as ": instruction#7, instruction#9", for messages.
  std::string names() const {
    std::string s;
    for (std::size_t i = 0; i < list().size() && i < 8; ++i) s += (i ? ", " : ": ") + describe(*list()[i]);
    if (list().size() > 8) s += ", ...";
    return s;
  }
};

}  // namespace detail

// Members of a collection, as a query has narrowed or ordered them, in order.
template <class T>
class View : public detail::Members<T, View<T>> {
 public:
  // The members `members`, in order, named `what` in messages.
  View(std::vector<T*> members, std::string what) : members_(std::move(members)), what_(std::move(what)) {}

 private:
  friend class detail::Members<T, View>;
  const std::vector<T*>& members() const { return members_; }
  const std::string& name() const { return what_; }

  std::vector<T*> members_;
  std::string what_;
};

namespace detail {

// What every kind of collection shares: the queries of Members, over its members from before the clock edge, in the
// kind's order. Self holds the tracker's collection as impl_, which no effect changes before the cycle's handlers
// have all run.
template <class T, class Self>
class Queries : public Members<T, Queries<T, Self>> {
 public:
  // The members from before the clock edge, as a view named after the collection.
  View<T> view() const { return View<T>(members(), name()); }

 protected:
  // Only a collection constructs one, as its base.
  Queries() = default;
  // Neither copied nor assigned, so neither is a collection, whose tracker keeps its address.
  Queries(const Queries&) = delete;
  Queries& operator=(const Queries&) = delete;

  const std::vector<T*>& members() const { return static_cast<const Self&>(*this).impl_.members(); }
  std::string name() const { return static_cast<const Self&>(*this).impl_.name(); }

 private:
  friend class Members<T, Queries>;
};

// What a queue and a ROB share besides their queries: members leave from the head, through pop, or all at once,
// through clear. Self holds a tracker Queue or Rob as impl_.
template <class T, class Self>
class QueueOps : public Queries<T, Self> {
 public:
  // The head, which leaves the queue with the next event emitted on it; or, for the k-th of a cycle's pops counting
  // from 0, member k. The pops of one cycle must take the first members, as many as there are pops.
  T& pop(std::size_t k = 0);

  // Every member, each of which leaves with the next event emitted on it.
  View<T> clear();

 protected:
  // Stages the removal of each of `members`, by clear or rollback, and returns them as the view `what`.
  View<T> leaving(std::vector<T*> members, const std::string& what);

  // The tracker's Queue or Rob that Self holds.
  auto& impl() { return static_cast<Self&>(*this).impl_; }
};

}  // namespace detail

// A set of objects that keeps the order they joined in. Queries see the members from before the clock edge; add and
// remove are effects of the next event emitted on the object.
template <class T>
class Collection : public detail::Queries<T, Collection<T>> {
 public:
  // Declares the set `name`, registered with the library.
  explicit Collection(const char* name)
      : impl_(detail::make_collection<eventtrace::Collection<T>>({detail::CollectionDecl::Kind::Set, name}, name)) {}

  // o joins the set, last in join order, with the next event emitted on it.
  void add(T& o);
  // o leaves the set with the next event emitted on it.
  void remove(T& o);

 private:
  friend class detail::Queries<T, Collection>;
  eventtrace::Collection<T> impl_;
};

// A FIFO: members join at the tail and leave from the head, all at once, or from the tail as its youngest members.
// Declared with `entries`, it may hold at most that many members at the end of a cycle. Queries see the members
// oldest first.
template <class T>
class Queue : public detail::QueueOps<T, Queue<T>> {
 public:
  // Declares the queue `name`, with no bound on its members.
  explicit Queue(const char* name)
      : impl_(detail::make_collection<eventtrace::Queue<T>>({detail::CollectionDecl::Kind::Queue, name}, name,
                                                             std::size_t{0})) {}
  // Declares the queue `name`, which may hold at most `entries` members at the end of a cycle.
  Queue(const char* name, std::size_t entries)
      : impl_(detail::make_collection<eventtrace::Queue<T>>({detail::CollectionDecl::Kind::Queue, name, entries},
                                                             name, entries)) {}

  // o joins the tail with the next event emitted on it.
  void add(T& o);

  // The k youngest members, k being the hardware's count of them, each of which leaves with the next event emitted on
  // it. The run stops if there are fewer than k.
  View<T> drop_youngest(std::size_t k);

 private:
  friend class detail::Queries<T, Queue>;
  friend class detail::QueueOps<T, Queue>;
  eventtrace::Queue<T> impl_;
};

// A queue of at most `entries` members whose tail allocates keys, as a reorder buffer's tail allocates tags. Keys
// count modulo `keys`, the size of the tag space. Queries see the members oldest first.
template <class T>
class Rob : public detail::QueueOps<T, Rob<T>> {
 public:
  // Declares the ROB `name` of at most `entries` members, its keys counting modulo `keys`, which must be at least
  // `entries`.
  Rob(const char* name, std::size_t entries, uint64_t keys)
      : impl_(detail::make_collection<eventtrace::Rob<T>>({detail::CollectionDecl::Kind::Rob, name, entries, keys},
                                                           name, entries, keys)) {}

  // o joins the tail with `key`, the hardware's tag, with the next event emitted on it. The key must be the one the
  // tail allocates next; the first addition sets where allocation starts.
  void add(uint64_t key, T& o);

  // The live member with `key`; the run stops if there is none.
  T& operator()(uint64_t key) const;

  // Moves the tail back to `new_tail`, the value the hardware writes into its tail pointer: the members from the one
  // with key `new_tail` through the youngest, each of which leaves with the next event emitted on it, and allocation
  // continues from `new_tail`. `new_tail` may also be the key the tail allocates next, which removes nothing; any
  // other key stops the run.
  View<T> rollback(uint64_t new_tail);

 private:
  friend class detail::Queries<T, Rob>;
  friend class detail::QueueOps<T, Rob>;
  eventtrace::Rob<T> impl_;
};

// Members under keys below `entries` that the hardware chooses, as from a free list. Queries see the members in the
// order they joined.
template <class T>
class Map : public detail::Queries<T, Map<T>> {
 public:
  // Declares the map `name`, with keys from 0 to `entries` - 1.
  Map(const char* name, std::size_t entries)
      : impl_(detail::make_collection<eventtrace::Map<T>>({detail::CollectionDecl::Kind::Map, name, entries}, name,
                                                           entries)) {}

  // o joins under `key` with the next event emitted on it. The key must be below the entries and free once the
  // cycle's removals apply.
  void add(uint64_t key, T& o);

  // o leaves with the next event emitted on it.
  void remove(T& o);

  // The member under `key`; the run stops if there is none.
  T& operator()(uint64_t key) const;

 private:
  friend class detail::Queries<T, Map>;
  eventtrace::Map<T> impl_;
};

}  // namespace oet
