"""比较两份发行包的 Protobuf 描述符，保护已有消息与 RPC 契约。"""

import zipfile

from release_assets import DESCRIPTOR, ReleaseError


def record(index, name, definition):
    if name in index:
        raise ReleaseError(f"duplicate Protobuf declaration {name}")
    index[name] = definition


def full_name(scope, name):
    return f"{scope}.{name}" if scope else f".{name}"


def enum_contract(enum):
    return {(value.name, value.number) for value in enum.value}


def index_message(index, scope, message):
    name = full_name(scope, message.name)
    fields = {}
    for field in message.field:
        oneof = None
        if field.HasField("oneof_index"):
            if not 0 <= field.oneof_index < len(message.oneof_decl):
                raise ReleaseError(f"invalid Protobuf oneof index in {name}")
            oneof = message.oneof_decl[field.oneof_index].name
        record(fields, field.number, (
            field.name, field.type, field.type_name, field.label, oneof,
            field.proto3_optional, field.default_value, field.json_name,
        ))
    record(index["messages"], name, (message.options.map_entry, fields))
    for child in message.nested_type:
        index_message(index, name, child)
    for enum in message.enum_type:
        record(index["enums"], full_name(name, enum.name), enum_contract(enum))


def contract(descriptor):
    index = {"messages": {}, "enums": {}, "methods": {}, "files": {}}
    for file in descriptor.file:
        if not file.package.startswith("codeagent.v1."):
            continue
        record(index["files"], file.name, (file.package, file.syntax))
        scope = f".{file.package}"
        for message in file.message_type:
            index_message(index, scope, message)
        for enum in file.enum_type:
            record(index["enums"], full_name(scope, enum.name), enum_contract(enum))
        for service in file.service:
            service_scope = full_name(scope, service.name)
            for method in service.method:
                record(index["methods"], full_name(service_scope, method.name), (
                    method.input_type, method.output_type, method.client_streaming, method.server_streaming,
                ))
    if not index["messages"] or not index["methods"]:
        raise ReleaseError("signed descriptor does not contain the CodeAgent v1 contract")
    return index


def compare_contracts(previous, candidate, required_field_label):
    for group in ("files", "methods"):
        for name, definition in previous[group].items():
            if candidate[group].get(name) != definition:
                raise ReleaseError(f"incompatible Protobuf {group} declaration {name}")
    for name, values in previous["enums"].items():
        if not values <= candidate["enums"].get(name, set()):
            raise ReleaseError(f"incompatible Protobuf enum {name}")
    for name, (map_entry, old_fields) in previous["messages"].items():
        new_entry, new_fields = candidate["messages"].get(name, (None, {}))
        if map_entry != new_entry:
            raise ReleaseError(f"incompatible Protobuf message {name}")
        for number, field in old_fields.items():
            if new_fields.get(number) != field:
                raise ReleaseError(f"incompatible Protobuf field {name}#{number}")
        for number in new_fields.keys() - old_fields.keys():
            if new_fields[number][3] == required_field_label:
                raise ReleaseError(f"required Protobuf field added to {name}#{number}")


def read_contract(release, descriptor_type, decode_error):
    with zipfile.ZipFile(release.snapshot) as bundle:
        descriptor = descriptor_type()
        try:
            descriptor.ParseFromString(bundle.read(DESCRIPTOR))
        except decode_error as error:
            raise ReleaseError("invalid signed Protobuf descriptor") from error
        return contract(descriptor)


def check_protobuf(candidate, previous):
    try:
        from google.protobuf.descriptor_pb2 import FileDescriptorSet, FieldDescriptorProto
        from google.protobuf.message import DecodeError
    except ImportError as error:
        raise ReleaseError("install the Python protobuf runtime for the release compatibility gate") from error
    # 结构检查限定已有 v1 字段和 RPC。旧消费端对新增业务语义的理解由实际交叉运行验证。
    new = read_contract(candidate, FileDescriptorSet, DecodeError)
    if previous:
        old = read_contract(previous, FileDescriptorSet, DecodeError)
        compare_contracts(old, new, FieldDescriptorProto.LABEL_REQUIRED)
    return {"files": len(new["files"]), "messages": len(new["messages"]), "rpc_methods": len(new["methods"])}
