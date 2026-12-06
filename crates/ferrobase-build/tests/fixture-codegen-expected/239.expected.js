import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { DirectEventHandler, Float, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeCommands from '../../../../../Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
import * as React from 'react';
type AndroidSwipeRefreshLayoutNativeProps = Readonly<{
  ...ViewProps,
  enabled?: WithDefault<boolean, true>,
  colors?: ?ReadonlyArray<ColorValue>,
  progressBackgroundColor?: ?ColorValue,
  size?: WithDefault<'default' | 'large', 'default'>,
  progressViewOffset?: WithDefault<Float, 0>,
  onRefresh?: ?DirectEventHandler<null>,
  refreshing: boolean,
}>;
type NativeType = HostComponent<AndroidSwipeRefreshLayoutNativeProps>;
interface NativeCommands {
  -setNativeRefreshing: (viewRef: React.ElementRef<NativeType>, value: boolean) => void
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'AndroidSwipeRefreshLayout';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "AndroidSwipeRefreshLayout",
  directEventTypes: {
    topRefresh: {
      registrationName: "onRefresh"
    }
  },
  validAttributes: {
    enabled: true,
    colors: {
      process: (req => 'default' in req ? req.default : req)(require('react-native/Libraries/StyleSheet/processColorArray'))
    },
    progressBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    size: true,
    progressViewOffset: true,
    refreshing: true,
    ...ConditionallyIgnoredEventHandlers({
      onRefresh: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  setNativeRefreshing(ref, value) {
    dispatchCommand(ref, "setNativeRefreshing", [value]);
  }
};
