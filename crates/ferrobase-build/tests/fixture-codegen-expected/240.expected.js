import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { DirectEventHandler, Float, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeCommands from '../../../../../Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
import * as React from 'react';
type PullToRefreshNativeProps = Readonly<{
  ...ViewProps,
  tintColor?: ?ColorValue,
  titleColor?: ?ColorValue,
  title?: WithDefault<string, null>,
  progressViewOffset?: WithDefault<Float, 0>,
  onRefresh?: ?DirectEventHandler<null>,
  refreshing: boolean,
}>;
type ComponentType = HostComponent<PullToRefreshNativeProps>;
interface NativeCommands {
  -setNativeRefreshing: (viewRef: React.ElementRef<ComponentType>, refreshing: boolean) => void
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'PullToRefreshView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "PullToRefreshView",
  directEventTypes: {
    topRefresh: {
      registrationName: "onRefresh"
    }
  },
  validAttributes: {
    tintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    titleColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    title: true,
    progressViewOffset: true,
    refreshing: true,
    ...ConditionallyIgnoredEventHandlers({
      onRefresh: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  setNativeRefreshing(ref, refreshing) {
    dispatchCommand(ref, "setNativeRefreshing", [refreshing]);
  }
};
