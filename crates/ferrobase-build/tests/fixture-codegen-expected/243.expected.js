import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { BubblingEventHandler, Int32, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeCommands from '../../../../../Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
import * as React from 'react';
type AndroidSwitchChangeEvent = Readonly<{
  value: boolean,
  target: Int32,
}>;
type AndroidSwitchNativeProps = Readonly<{
  ...ViewProps,
  disabled?: WithDefault<boolean, false>,
  enabled?: WithDefault<boolean, true>,
  thumbColor?: ?ColorValue,
  trackColorForFalse?: ?ColorValue,
  trackColorForTrue?: ?ColorValue,
  value?: WithDefault<boolean, false>,
  on?: WithDefault<boolean, false>,
  thumbTintColor?: ?ColorValue,
  trackTintColor?: ?ColorValue,
  onChange?: BubblingEventHandler<AndroidSwitchChangeEvent>,
}>;
type NativeType = HostComponent<AndroidSwitchNativeProps>;
interface NativeCommands {
  -setNativeValue: (viewRef: React.ElementRef<NativeType>, value: boolean) => void
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'AndroidSwitch';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "AndroidSwitch",
  bubblingEventTypes: {
    topChange: {
      phasedRegistrationNames: {
        captured: "onChangeCapture",
        bubbled: "onChange"
      }
    }
  },
  validAttributes: {
    disabled: true,
    enabled: true,
    thumbColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    trackColorForFalse: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    trackColorForTrue: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    value: true,
    on: true,
    thumbTintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    trackTintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    ...ConditionallyIgnoredEventHandlers({
      onChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  setNativeValue(ref, value) {
    dispatchCommand(ref, "setNativeValue", [value]);
  }
};
