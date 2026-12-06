'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';

// Internal export, not part of stable library API.
export interface NativeProps extends ViewProps {
  accessibilityContainerViewIsModal?: CT.WithDefault<boolean, true>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSFullWindowOverlay';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSFullWindowOverlay",
  validAttributes: {
    accessibilityContainerViewIsModal: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
