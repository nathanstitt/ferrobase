import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { BubblingEventHandler, Int32, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeCommands from '../../../../../Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
import * as React from 'react';
type NativeSwitchChangeEvent = Readonly<{
  value: boolean,
  target: Int32,
}>;
type SwitchNativeProps = Readonly<{
  ...ViewProps,
  disabled?: WithDefault<boolean, false>,
  value?: WithDefault<boolean, false>,
  tintColor?: ?ColorValue,
  onTintColor?: ?ColorValue,
  thumbTintColor?: ?ColorValue,
  thumbColor?: ?ColorValue,
  trackColorForFalse?: ?ColorValue,
  trackColorForTrue?: ?ColorValue,
  onChange?: ?BubblingEventHandler<NativeSwitchChangeEvent>,
}>;
type ComponentType = HostComponent<SwitchNativeProps>;
interface NativeCommands {
  -setValue: (viewRef: React.ElementRef<ComponentType>, value: boolean) => void
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'RCTSwitch';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RCTSwitch",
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
    value: true,
    tintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    onTintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    thumbTintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    thumbColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    trackColorForFalse: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    trackColorForTrue: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    ...ConditionallyIgnoredEventHandlers({
      onChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  setValue(ref, value) {
    dispatchCommand(ref, "setValue", [value]);
  }
};
