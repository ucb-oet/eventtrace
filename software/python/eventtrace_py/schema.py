"""Declarations shared by the manifest builder and the encoder."""

from __future__ import annotations

import inspect
import types
from dataclasses import dataclass
from enum import Enum, IntEnum
from functools import wraps
from typing import Annotated, Union, get_args, get_origin, get_type_hints

# The names every record already has, which no field of an event or an object type may take.
RESERVED_FIELD_NAMES = ("cycle", "event_id", "site_id", "subject")

class Lifecycle(Enum):
    """What an event does to its subject's life; the manifest's `lifecycle` value."""

    CREATE = "create"
    COMPLETE = "complete"
    ABORT = "abort"


class Role(Enum):
    """What an Id field means beyond its value, as the manifest's `role` names it.

    Attached as metadata, as in `Annotated[Id[Instruction] | None, Role.BLOCKED_BY]`.
    """

    PARENT = "parent"
    BLOCKED_BY = "blocked_by"
    ABORTED_BY = "aborted_by"


@dataclass(frozen=True)
class UInt:
    """An unsigned integer field's width, 1 to 64 bits: `Annotated[int, UInt(w)]`."""

    width: int

    def __post_init__(self):
        """Rejects a width that is not an int from 1 to 64."""
        if type(self.width) is not int or not 1 <= self.width <= 64:
            raise ValueError("integer width must be between 1 and 64")


@dataclass(frozen=True)
class SInt(UInt):
    """A signed integer field's width, 1 to 64 bits; the trace zigzag-encodes it."""

    pass


U8 = Annotated[int, UInt(8)]
U16 = Annotated[int, UInt(16)]
U32 = Annotated[int, UInt(32)]
U64 = Annotated[int, UInt(64)]
I32 = Annotated[int, SInt(32)]
I64 = Annotated[int, SInt(64)]


class _Marker:
    """A field marker: `Marker[T]` is `T` with the marker class as its metadata."""

    @classmethod
    def __class_getitem__(cls, ty):
        """Returns `ty` annotated with this marker class."""
        return Annotated[ty, cls]


class Field(_Marker):
    """Marks an object field the object holds, as an attribute or a property.

    An event parameter of its name is read from the object rather than passed.
    """

    pass


class Extra(_Marker):
    """Marks a trace-only object field, which the object does not hold.

    Events record it as a parameter, or set it by a constant given to `@event`.
    """

    pass


class Identity(_Marker):
    """Marks the object field holding the object's ID: one per object type, unsigned."""

    pass


@dataclass(frozen=True)
class _Ref:
    """The metadata `Id[T]` attaches: the object type an Id field refers to."""

    target: type


class Id:
    """`Id[T]` is a field holding the ID of a T object, or the object itself."""

    @classmethod
    def __class_getitem__(cls, target):
        """Returns `int` annotated with a reference to `target`."""
        return Annotated[int, _Ref(target)]


@dataclass
class FieldSpec:
    """A declared field: its manifest entry, what encoding a value of it needs, and its marker.

    `held` is a `Field` the object holds, `extra` a trace-only `Extra` field.
    """

    name: str
    schema: dict
    enum: type[IntEnum] | None = None
    reference: type | None = None
    optional: bool = False
    identity: bool = False
    held: bool = False
    extra: bool = False

    def encode(self, value):
        """Checks `value` against the field and returns the integer the trace carries.

        An object becomes its ID, an enum its value, and a bool 0 or 1; a signed value
        is zigzag-encoded. None, for an optional field, stays None, meaning absent.
        Raises for a missing required value, a wrong type, or a value outside the width.
        Under `python -O`, which clears __debug__, it checks nothing, so a wrong value
        makes a trace the reader refuses.
        """
        if value is None:
            if __debug__ and not self.optional:
                raise ValueError(f"{self.name} is required")
            return None
        if self.reference is not None and isinstance(value, self.reference):
            value = value.trace_identity()
        if self.enum is not None:
            if __debug__ and type(value) is not self.enum:
                raise TypeError(f"{self.name} must be {self.enum.__name__}")
            value = int(value)
        if self.schema["type"] == "Bool":
            if __debug__ and type(value) is not bool:
                raise TypeError(f"{self.name} must be bool")
            return int(value)
        if __debug__:
            if not isinstance(value, int) or isinstance(value, bool):
                raise TypeError(f"{self.name} must be an integer")
            width = self.schema.get("width", 64)
            signed = self.schema["type"] == "SInt"
            lower, upper = (
                (-(1 << (width - 1)), 1 << (width - 1)) if signed else (0, 1 << width)
            )
            if not lower <= value < upper:
                raise ValueError(f"{self.name}={value} is outside its {width}-bit range")
        return ((value << 1) ^ (value >> 63)) if self.schema["type"] == "SInt" else value


def field(name, annotation):
    """Builds the FieldSpec that a type annotation declares.

    Unwraps Annotated metadata and Optional, which makes the field optional, and takes
    the type from Id[T], bool, an IntEnum, or an int with a UInt or SInt width, and the
    role, identity, held, and extra from the markers. Raises TypeError for a reserved
    name or an annotation it cannot encode.
    """
    if name in RESERVED_FIELD_NAMES:
        raise TypeError(
            f"{name} is a reserved name: every record already has {', '.join(RESERVED_FIELD_NAMES)}"
        )
    metadata = []
    optional = False
    while True:
        origin, args = get_origin(annotation), get_args(annotation)
        if origin is Annotated:
            annotation = args[0]
            metadata.extend(args[1:])
        elif origin in (Union, types.UnionType) and type(None) in args:
            choices = [a for a in args if a is not type(None)]
            if len(choices) != 1:
                raise TypeError(f"{name}: optional fields must have one value type")
            annotation, optional = choices[0], True
        else:
            break
    schema = {"name": name}
    enum = reference = None
    number = next((m for m in metadata if isinstance(m, UInt)), None)
    ref = next((m for m in metadata if isinstance(m, _Ref)), None)
    if ref:
        reference = ref.target
        schema.update(type="Id", object=reference.__eventtrace_name__)
    elif annotation is bool:
        schema.update(type="Bool", width=1)
    elif inspect.isclass(annotation) and issubclass(annotation, IntEnum):
        enum = annotation
        if any(not 0 <= v.value < 1 << 64 for v in enum):
            raise ValueError(f"{enum.__name__} must contain unsigned 64-bit values")
        schema.update(
            type="Enum",
            enum=enum.__name__,
            width=max(1, max((v.value.bit_length() for v in enum), default=1)),
        )
    elif annotation is int and number:
        schema.update(
            type="SInt" if isinstance(number, SInt) else "UInt", width=number.width
        )
    else:
        raise TypeError(
            f"{name}: use an explicit integer width, bool, IntEnum, or Id[T]"
        )
    role = next((m for m in metadata if isinstance(m, Role)), None)
    if role:
        if not ref:
            raise TypeError(f"{name}: a relationship role requires Id[T]")
        schema["role"] = role.value
    if optional:
        schema["optional"] = True
    return FieldSpec(
        name,
        schema,
        enum,
        reference,
        optional,
        Identity in metadata,
        Field in metadata,
        Extra in metadata,
    )


def object_fields(cls):
    """An object class's fields, from its annotations and its properties' return types.

    Keeps the Identity field and the Field and Extra ones; other annotations are the model's own.
    """
    hints = get_type_hints(cls, localns={cls.__name__: cls}, include_extras=True)
    for name, member in inspect.getmembers(cls):
        if isinstance(member, property):
            annotation = get_type_hints(
                member.fget, localns={cls.__name__: cls}, include_extras=True
            ).get("return")
            if annotation is not None:
                hints[name] = annotation
    fields = []
    for name, annotation in hints.items():
        if get_origin(annotation) is Annotated:
            f = field(name, annotation)
            if f.identity or f.held or f.extra:
                fields.append(f)
    return fields


class Events:
    """The base of the class that holds a source's events, nested in the source class.

    A source class declares its events in one nested subclass, by convention `class et(Events)`, so that they do not
    share a namespace with the model's own methods. On an instance of the source, the nested class's attribute is an
    instance of it bound to that source, whose event methods record with the source as their subject: `uop.et.fetch(c)`.
    """

    __slots__ = ("_source",)

    def __init__(self, source):
        """Binds the events to `source`, the instance they record for."""
        self._source = source


class _EventsAttribute:
    """Stands in a source class for its nested Events class.

    Read from an instance, it gives the Events bound to that instance; read from the class, the Events class itself,
    so that a subclass can extend it as `class et(Base.et)`.
    """

    def __init__(self, events):
        """Holds `events`, the nested Events class."""
        self.events = events

    def __get__(self, source, owner=None):
        """Returns the events bound to `source`, or the Events class when read from the class."""
        return self.events if source is None else self.events(source)


class TraceSource:
    """A model component connected to a shared writer; no simulation state.

    Its events are declared in a nested Events class (see `Events`), which a subclass inherits.
    """

    def __init_subclass__(cls, **kwargs):
        """Finds the class's nested Events class, and replaces it with an attribute that binds it.

        Raises TypeError for an event method declared on the class itself, or for more than one nested Events class.
        A class without one inherits its base's.
        """
        super().__init_subclass__(**kwargs)
        for name, member in vars(cls).items():
            if hasattr(member, "__eventtrace_event__"):
                raise TypeError(
                    f"{cls.__name__}.{name}: declare events in a nested Events class, as `class et(Events)`"
                )
        nested = [
            (name, member)
            for name, member in vars(cls).items()
            if inspect.isclass(member) and issubclass(member, Events)
        ]
        if len(nested) > 1:
            names = ", ".join(name for name, _ in nested)
            raise TypeError(f"{cls.__name__}: declare its events in one nested Events class, not {names}")
        for name, events in nested:
            setattr(cls, name, _EventsAttribute(events))
            cls.__eventtrace_events__ = events

    def bind_trace(self, writer, *, scope=""):
        """Sends this source's events to `writer`, under `scope`; returns self.

        The writer must have the source's class registered with `scope`. Until bound,
        the source's event methods record nothing.
        """
        self._eventtrace_writer = writer
        self._eventtrace_scope = scope
        return self


class TracedObject(TraceSource):
    """A source that is an object: its events' subject, named by its Identity field."""

    def trace_identity(self):
        """The object's ID, its Identity field's value as the trace carries it."""
        f = type(self).__eventtrace_identity__
        return f.encode(getattr(self, f.name))


def object_type(*, name):
    """Class decorator declaring a TracedObject subclass as the object type `name`."""

    def decorate(cls):
        """Records `cls`'s name and fields, checking it has one unsigned identity and gives each field one marker."""
        if not issubclass(cls, TracedObject):
            raise TypeError("traced objects must inherit TracedObject")
        cls.__eventtrace_name__ = name
        fields = object_fields(cls)
        for f in fields:
            if f.identity + f.held + f.extra > 1:
                raise TypeError(f"{name}.{f.name}: mark a field Identity, Field, or Extra, one of them")
        ids = [f for f in fields if f.identity]
        if len(ids) != 1 or ids[0].schema["type"] != "UInt":
            raise TypeError(f"{name}: declare exactly one unsigned Identity field")
        cls.__eventtrace_identity__ = ids[0]
        cls.__eventtrace_fields__ = [f for f in fields if not f.identity]
        cls.__eventtrace_held__ = frozenset(f.name for f in fields if f.held)
        return cls

    return decorate


@dataclass(eq=False)
class Event:
    """An event method's declaration, which `event` attaches to its recorder.

    `blocks` says whether its site finds the subject blocked, and `constants` maps
    the object fields it assigns to their values.
    """

    function: object
    lifecycle: Lifecycle | None
    blocks: bool
    constants: dict

    def __post_init__(self):
        """Reads the signature: (self, cycle), then each field, named and annotated."""
        self.signature = inspect.signature(self.function)
        parameters = list(self.signature.parameters.values())
        if len(parameters) < 2 or [p.name for p in parameters[:2]] != ["self", "cycle"]:
            raise TypeError("event methods start with (self, cycle, ...)")
        if any(p.kind in (p.VAR_POSITIONAL, p.VAR_KEYWORD) for p in parameters):
            raise TypeError("event methods must declare each field explicitly")
        for p in parameters[2:]:
            if p.annotation is p.empty:
                raise TypeError(f"{p.name}: event fields need a type annotation")
        if self.lifecycle is not None and not isinstance(self.lifecycle, Lifecycle):
            raise TypeError("lifecycle must be a Lifecycle value")

    def fields(self, cls):
        """The event's fields on source class `cls`, sorted by name: its parameters after cycle, and its constants.

        A constant sets one of the object's Extra fields. A parameter named after one of the object's fields must
        have its type, and a create event must record the object's parent, if it has one. Raises TypeError
        otherwise.
        """
        hints = get_type_hints(self.function, include_extras=True)
        result = {
            name: field(name, hints[name])
            for name in self.signature.parameters
            if name not in ("self", "cycle")
        }
        declared = {f.name: f for f in getattr(cls, "__eventtrace_fields__", [])}
        for name in self.constants:
            if name not in declared or not declared[name].extra:
                raise TypeError(f"{name}: an event constant sets one of the object's Extra fields")
            if name in result:
                raise TypeError(f"{name}: declared as both a parameter and a constant")
            result[name] = declared[name]
        for f in result.values():
            if f.name in declared and f.schema != declared[f.name].schema:
                raise TypeError(f"{f.name}: event field disagrees with its object field")
        if self.lifecycle is Lifecycle.CREATE:
            for f in declared.values():
                if f.schema.get("role") == Role.PARENT.value and f.name not in result:
                    raise TypeError(f"{f.name}: the create event records the object's parent")
        return sorted(result.values(), key=lambda f: f.name)

    def call_signature(self, cls):
        """The signature a call on an object of `cls` binds: the method's, without the fields the object holds."""
        held = getattr(cls, "__eventtrace_held__", frozenset())
        cached = self.__dict__.setdefault("_call_signatures", {})
        if cls not in cached:
            parameters = [p for p in self.signature.parameters.values() if p.name not in held]
            cached[cls] = self.signature.replace(parameters=parameters)
        return cached[cls]


def event(function=None, *, lifecycle=None, blocks=False, **constants):
    """Implement an event method from its declaration; the body is not executed."""

    def decorate(fn):
        """Returns a recorder for `fn`, with its Event as `__eventtrace_event__`."""
        descriptor = Event(fn, lifecycle, blocks, constants)

        @wraps(fn)
        def emit(self, *args, **kwargs):
            """Records the call, with the constants and the fields the source holds, as one event at `cycle`.

            `self` is the Events bound to the source, which records the event. A parameter named after a Field of
            the source is read from it, and passing it raises TypeError. Does nothing while the source is unbound.
            """
            source = self._source
            writer = getattr(source, "_eventtrace_writer", None)
            if writer is None:
                return
            bound = descriptor.call_signature(type(source)).bind(self, *args, **kwargs)
            bound.apply_defaults()
            values = dict(bound.arguments)
            del values["self"]
            cycle = values.pop("cycle")
            values.update(descriptor.constants)
            held = getattr(type(source), "__eventtrace_held__", frozenset())
            for name in held.intersection(descriptor.signature.parameters):
                values[name] = getattr(source, name)
            writer._emit(source, descriptor, cycle, values)

        emit.__eventtrace_event__ = descriptor
        return emit

    return decorate(function) if function is not None else decorate
