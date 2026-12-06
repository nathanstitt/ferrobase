'use client';

import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
import { codegenNativeCommands, codegenNativeComponent } from 'react-native';
import { PlatformIconIOS } from './StackHeaderItemIOSNativeComponent';
import { UnsafeMixed } from '../../codegenUtils';
export type MenuItemPressEvent = Readonly<{
  menuItemId: string;
}>;
export type MenuSelectionChangeEvent = Readonly<{
  menuId: string;
  selectedMenuItemIds: string[];
}>;
export interface NativeProps extends ViewProps {
  title?: string | undefined;
  subtitle?: string | undefined;
  hidden?: CT.WithDefault<boolean, false>;
  transparent?: CT.WithDefault<boolean, false>;
  backButtonHidden?: CT.WithDefault<boolean, false>;

  // iOS-specific props
  largeTitle?: string | undefined;
  largeSubtitle?: string | undefined;
  largeTitleEnabled?: CT.WithDefault<boolean, false>;
  onMenuItemPress?: CT.DirectEventHandler<MenuItemPressEvent> | undefined;
  onMenuSelectionChange?: CT.DirectEventHandler<MenuSelectionChangeEvent> | undefined;
}
type ComponentType = HostComponent<NativeProps>;

// Codegen requires a concrete interface — bare `object` causes
// "Unknown primitive type TSObjectKeyword". Fields are intentionally
// loose (all optional) because the native side uses 3-state semantics
// (key absent = no change, null = reset, value = set).
export interface NativeMenuElementOptionsIOS {
  title?: string | null | undefined;
  icon?: UnsafeMixed<PlatformIconIOS> | null | undefined;
  toggleState?: boolean | undefined;
}
export interface NativeCommands {
  setMenuItemOptions: (viewRef: React.ComponentRef<ComponentType>, menuElementId: string,
  // Array wrapper due to codegen limitation — only the first element is used.
  options: NativeMenuElementOptionsIOS[]) => void;
  setMenuOptions: (viewRef: React.ComponentRef<ComponentType>, menuElementId: string,
  // Array wrapper due to codegen limitation — only the first element is used.
  options: NativeMenuElementOptionsIOS[]) => void;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'RNSStackHeaderConfigIOS';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSStackHeaderConfigIOS",
  directEventTypes: {
    topMenuItemPress: {
      registrationName: "onMenuItemPress"
    },
    topMenuSelectionChange: {
      registrationName: "onMenuSelectionChange"
    }
  },
  validAttributes: {
    title: true,
    subtitle: true,
    hidden: true,
    transparent: true,
    backButtonHidden: true,
    largeTitle: true,
    largeSubtitle: true,
    largeTitleEnabled: true,
    ...ConditionallyIgnoredEventHandlers({
      onMenuItemPress: true,
      onMenuSelectionChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  setMenuItemOptions(ref, menuElementId, options) {
    dispatchCommand(ref, "setMenuItemOptions", [menuElementId, options]);
  },
  setMenuOptions(ref, menuElementId, options) {
    dispatchCommand(ref, "setMenuOptions", [menuElementId, options]);
  }
};
