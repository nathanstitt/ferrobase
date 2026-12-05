/* eslint-disable import-x/no-default-export */
import * as React from 'react';
import { codegenNativeCommands, codegenNativeComponent, type CodegenTypes, type HostComponent, type ViewProps } from 'react-native';
export interface NativeProps extends ViewProps {
  direction?: CodegenTypes.WithDefault<'vertical' | 'horizontal', 'vertical'>;
  edge?: CodegenTypes.WithDefault<'top' | 'right' | 'bottom' | 'left', 'top'>;
  adaptive?: CodegenTypes.WithDefault<boolean, true>;
}
interface NativeCommands {
  relayout(viewRef: React.ComponentRef<HostComponent<NativeProps>>): void;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'ReactNavigationCornerInsetView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "ReactNavigationCornerInsetView",
  validAttributes: {
    direction: true,
    edge: true,
    adaptive: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  relayout(ref) {
    dispatchCommand(ref, "relayout", []);
  }
};
