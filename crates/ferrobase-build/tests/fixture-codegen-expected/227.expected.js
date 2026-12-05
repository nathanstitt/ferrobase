'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
type EnvironmentChangeEvent = {
  environment: 'regular' | 'inline';
};
export interface NativeProps extends ViewProps {
  onEnvironmentChange?: CT.DirectEventHandler<EnvironmentChangeEvent> | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSTabsBottomAccessory';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSTabsBottomAccessory",
  directEventTypes: {
    topEnvironmentChange: {
      registrationName: "onEnvironmentChange"
    }
  },
  validAttributes: {
    ...ConditionallyIgnoredEventHandlers({
      onEnvironmentChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
