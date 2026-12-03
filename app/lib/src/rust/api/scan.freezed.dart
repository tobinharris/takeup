// GENERATED CODE - DO NOT MODIFY BY HAND
// coverage:ignore-file
// ignore_for_file: type=lint, type=warning, deprecated_member_use, deprecated_member_use_from_same_package
// ignore_for_file: unused_element, deprecated_member_use, deprecated_member_use_from_same_package, use_function_type_syntax_for_parameters, unnecessary_const, avoid_init_to_null, invalid_override_different_default_values_named, prefer_expression_function_bodies, annotate_overrides, invalid_annotation_target, unnecessary_question_mark

part of 'scan.dart';

// **************************************************************************
// FreezedGenerator
// **************************************************************************

// GENERATED CODE - DO NOT MODIFY BY HAND
// dart format off
T _$identity<T>(T value) => value;
/// @nodoc
mixin _$SongStatusDto {





@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is SongStatusDto);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'SongStatusDto()';
}


}

/// @nodoc
class $SongStatusDtoCopyWith<$Res>  {
$SongStatusDtoCopyWith(SongStatusDto _, $Res Function(SongStatusDto) __);
}


/// Adds pattern-matching-related methods to [SongStatusDto].
extension SongStatusDtoPatterns on SongStatusDto {
/// A variant of `map` that fallback to returning `orElse`.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case _:
///     return orElse();
/// }
/// ```

@optionalTypeArgs TResult maybeMap<TResult extends Object?>({TResult Function( SongStatusDto_Ok value)?  ok,TResult Function( SongStatusDto_NeedsRename value)?  needsRename,TResult Function( SongStatusDto_Dual value)?  dual,TResult Function( SongStatusDto_Empty value)?  empty,TResult Function( SongStatusDto_Ambiguous value)?  ambiguous,required TResult orElse(),}){
final _that = this;
switch (_that) {
case SongStatusDto_Ok() when ok != null:
return ok(_that);case SongStatusDto_NeedsRename() when needsRename != null:
return needsRename(_that);case SongStatusDto_Dual() when dual != null:
return dual(_that);case SongStatusDto_Empty() when empty != null:
return empty(_that);case SongStatusDto_Ambiguous() when ambiguous != null:
return ambiguous(_that);case _:
  return orElse();

}
}
/// A `switch`-like method, using callbacks.
///
/// Callbacks receives the raw object, upcasted.
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case final Subclass2 value:
///     return ...;
/// }
/// ```

@optionalTypeArgs TResult map<TResult extends Object?>({required TResult Function( SongStatusDto_Ok value)  ok,required TResult Function( SongStatusDto_NeedsRename value)  needsRename,required TResult Function( SongStatusDto_Dual value)  dual,required TResult Function( SongStatusDto_Empty value)  empty,required TResult Function( SongStatusDto_Ambiguous value)  ambiguous,}){
final _that = this;
switch (_that) {
case SongStatusDto_Ok():
return ok(_that);case SongStatusDto_NeedsRename():
return needsRename(_that);case SongStatusDto_Dual():
return dual(_that);case SongStatusDto_Empty():
return empty(_that);case SongStatusDto_Ambiguous():
return ambiguous(_that);}
}
/// A variant of `map` that fallback to returning `null`.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case _:
///     return null;
/// }
/// ```

@optionalTypeArgs TResult? mapOrNull<TResult extends Object?>({TResult? Function( SongStatusDto_Ok value)?  ok,TResult? Function( SongStatusDto_NeedsRename value)?  needsRename,TResult? Function( SongStatusDto_Dual value)?  dual,TResult? Function( SongStatusDto_Empty value)?  empty,TResult? Function( SongStatusDto_Ambiguous value)?  ambiguous,}){
final _that = this;
switch (_that) {
case SongStatusDto_Ok() when ok != null:
return ok(_that);case SongStatusDto_NeedsRename() when needsRename != null:
return needsRename(_that);case SongStatusDto_Dual() when dual != null:
return dual(_that);case SongStatusDto_Empty() when empty != null:
return empty(_that);case SongStatusDto_Ambiguous() when ambiguous != null:
return ambiguous(_that);case _:
  return null;

}
}
/// A variant of `when` that fallback to an `orElse` callback.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case _:
///     return orElse();
/// }
/// ```

@optionalTypeArgs TResult maybeWhen<TResult extends Object?>({TResult Function()?  ok,TResult Function( String from)?  needsRename,TResult Function( String from)?  dual,TResult Function()?  empty,TResult Function( List<String> middles)?  ambiguous,required TResult orElse(),}) {final _that = this;
switch (_that) {
case SongStatusDto_Ok() when ok != null:
return ok();case SongStatusDto_NeedsRename() when needsRename != null:
return needsRename(_that.from);case SongStatusDto_Dual() when dual != null:
return dual(_that.from);case SongStatusDto_Empty() when empty != null:
return empty();case SongStatusDto_Ambiguous() when ambiguous != null:
return ambiguous(_that.middles);case _:
  return orElse();

}
}
/// A `switch`-like method, using callbacks.
///
/// As opposed to `map`, this offers destructuring.
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case Subclass2(:final field2):
///     return ...;
/// }
/// ```

@optionalTypeArgs TResult when<TResult extends Object?>({required TResult Function()  ok,required TResult Function( String from)  needsRename,required TResult Function( String from)  dual,required TResult Function()  empty,required TResult Function( List<String> middles)  ambiguous,}) {final _that = this;
switch (_that) {
case SongStatusDto_Ok():
return ok();case SongStatusDto_NeedsRename():
return needsRename(_that.from);case SongStatusDto_Dual():
return dual(_that.from);case SongStatusDto_Empty():
return empty();case SongStatusDto_Ambiguous():
return ambiguous(_that.middles);}
}
/// A variant of `when` that fallback to returning `null`
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case _:
///     return null;
/// }
/// ```

@optionalTypeArgs TResult? whenOrNull<TResult extends Object?>({TResult? Function()?  ok,TResult? Function( String from)?  needsRename,TResult? Function( String from)?  dual,TResult? Function()?  empty,TResult? Function( List<String> middles)?  ambiguous,}) {final _that = this;
switch (_that) {
case SongStatusDto_Ok() when ok != null:
return ok();case SongStatusDto_NeedsRename() when needsRename != null:
return needsRename(_that.from);case SongStatusDto_Dual() when dual != null:
return dual(_that.from);case SongStatusDto_Empty() when empty != null:
return empty();case SongStatusDto_Ambiguous() when ambiguous != null:
return ambiguous(_that.middles);case _:
  return null;

}
}

}

/// @nodoc


class SongStatusDto_Ok extends SongStatusDto {
  const SongStatusDto_Ok(): super._();
  






@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is SongStatusDto_Ok);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'SongStatusDto.ok()';
}


}




/// @nodoc


class SongStatusDto_NeedsRename extends SongStatusDto {
  const SongStatusDto_NeedsRename({required this.from}): super._();
  

 final  String from;

/// Create a copy of SongStatusDto
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$SongStatusDto_NeedsRenameCopyWith<SongStatusDto_NeedsRename> get copyWith => _$SongStatusDto_NeedsRenameCopyWithImpl<SongStatusDto_NeedsRename>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is SongStatusDto_NeedsRename&&(identical(other.from, from) || other.from == from));
}


@override
int get hashCode {
    return Object.hash(runtimeType,from);
}

@override
String toString() {
    return 'SongStatusDto.needsRename(from: $from)';
}


}

/// @nodoc
abstract mixin class $SongStatusDto_NeedsRenameCopyWith<$Res> implements $SongStatusDtoCopyWith<$Res> {
  factory $SongStatusDto_NeedsRenameCopyWith(SongStatusDto_NeedsRename value, $Res Function(SongStatusDto_NeedsRename) _then) = _$SongStatusDto_NeedsRenameCopyWithImpl;
@useResult
$Res call({
 String from
});




}
/// @nodoc
class _$SongStatusDto_NeedsRenameCopyWithImpl<$Res>
    implements $SongStatusDto_NeedsRenameCopyWith<$Res> {
  _$SongStatusDto_NeedsRenameCopyWithImpl(this._self, this._then);

  final SongStatusDto_NeedsRename _self;
  final $Res Function(SongStatusDto_NeedsRename) _then;

/// Create a copy of SongStatusDto
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? from = null,}) {
  return _then(SongStatusDto_NeedsRename(
from: null == from ? _self.from : from // ignore: cast_nullable_to_non_nullable
as String,
  ));
}


}

/// @nodoc


class SongStatusDto_Dual extends SongStatusDto {
  const SongStatusDto_Dual({required this.from}): super._();
  

 final  String from;

/// Create a copy of SongStatusDto
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$SongStatusDto_DualCopyWith<SongStatusDto_Dual> get copyWith => _$SongStatusDto_DualCopyWithImpl<SongStatusDto_Dual>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is SongStatusDto_Dual&&(identical(other.from, from) || other.from == from));
}


@override
int get hashCode {
    return Object.hash(runtimeType,from);
}

@override
String toString() {
    return 'SongStatusDto.dual(from: $from)';
}


}

/// @nodoc
abstract mixin class $SongStatusDto_DualCopyWith<$Res> implements $SongStatusDtoCopyWith<$Res> {
  factory $SongStatusDto_DualCopyWith(SongStatusDto_Dual value, $Res Function(SongStatusDto_Dual) _then) = _$SongStatusDto_DualCopyWithImpl;
@useResult
$Res call({
 String from
});




}
/// @nodoc
class _$SongStatusDto_DualCopyWithImpl<$Res>
    implements $SongStatusDto_DualCopyWith<$Res> {
  _$SongStatusDto_DualCopyWithImpl(this._self, this._then);

  final SongStatusDto_Dual _self;
  final $Res Function(SongStatusDto_Dual) _then;

/// Create a copy of SongStatusDto
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? from = null,}) {
  return _then(SongStatusDto_Dual(
from: null == from ? _self.from : from // ignore: cast_nullable_to_non_nullable
as String,
  ));
}


}

/// @nodoc


class SongStatusDto_Empty extends SongStatusDto {
  const SongStatusDto_Empty(): super._();
  






@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is SongStatusDto_Empty);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'SongStatusDto.empty()';
}


}




/// @nodoc


class SongStatusDto_Ambiguous extends SongStatusDto {
  const SongStatusDto_Ambiguous({required  List<String> middles}): _middles = middles,super._();
  

 final  List<String> _middles;
 List<String> get middles {
  if (_middles is EqualUnmodifiableListView) return _middles;
  // ignore: implicit_dynamic_type
  return EqualUnmodifiableListView(_middles);
}


/// Create a copy of SongStatusDto
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$SongStatusDto_AmbiguousCopyWith<SongStatusDto_Ambiguous> get copyWith => _$SongStatusDto_AmbiguousCopyWithImpl<SongStatusDto_Ambiguous>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is SongStatusDto_Ambiguous&&const DeepCollectionEquality().equals(other.middles, _middles));
}


@override
int get hashCode {
    return Object.hash(runtimeType,const DeepCollectionEquality().hash(_middles));
}

@override
String toString() {
    return 'SongStatusDto.ambiguous(middles: $middles)';
}


}

/// @nodoc
abstract mixin class $SongStatusDto_AmbiguousCopyWith<$Res> implements $SongStatusDtoCopyWith<$Res> {
  factory $SongStatusDto_AmbiguousCopyWith(SongStatusDto_Ambiguous value, $Res Function(SongStatusDto_Ambiguous) _then) = _$SongStatusDto_AmbiguousCopyWithImpl;
@useResult
$Res call({
 List<String> middles
});




}
/// @nodoc
class _$SongStatusDto_AmbiguousCopyWithImpl<$Res>
    implements $SongStatusDto_AmbiguousCopyWith<$Res> {
  _$SongStatusDto_AmbiguousCopyWithImpl(this._self, this._then);

  final SongStatusDto_Ambiguous _self;
  final $Res Function(SongStatusDto_Ambiguous) _then;

/// Create a copy of SongStatusDto
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? middles = null,}) {
  return _then(SongStatusDto_Ambiguous(
middles: null == middles ? _self._middles : middles // ignore: cast_nullable_to_non_nullable
as List<String>,
  ));
}


}

// dart format on
